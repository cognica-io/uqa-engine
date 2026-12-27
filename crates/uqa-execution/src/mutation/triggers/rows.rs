//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Trigger row images and OLD/NEW variable binding.
use super::{
    BTreeMap, BTreeSet, DocId, Document, ResolvedVariable, Result, SQLError, TriggerContext, Value,
    VariableResolver,
};

use uqa_sql::{
    ast::{ColumnType, Expr, InternalColumnRef},
    catalog::events::{TriggerField, TriggerInput, TriggerPredicate},
    schema::columns::SystemAttribute,
};
use uqa_storage::DocumentMetadata;

/// BEFORE sees the current source tuple. AFTER sees the headers selected by
/// the mutation, even when UPDATE reused the same document identifier.
pub(super) enum TriggerHeaders {
    Before(DocId),
    Captured {
        old: Option<DocumentMetadata>,
        new: Option<DocumentMetadata>,
    },
}

pub(super) struct TriggerVariableResolver<'a> {
    pub(super) predicate: &'a TriggerPredicate,
    pub(super) row_type: &'a dyn Fn() -> Result<uqa_sql::ast::CompositeTypeReference>,
    pub(super) system_attribute: &'a mut dyn FnMut(TriggerInput, SystemAttribute) -> Result<Value>,
    pub(super) old: &'a Value,
    pub(super) new: &'a Value,
    pub(super) columns: &'a BTreeMap<String, TriggerColumnMetadata>,
}

pub(super) struct TriggerColumnMetadata {
    type_name: String,
    collation_oid: Option<u32>,
}

impl TriggerHeaders {
    pub(super) fn system_attribute(
        &mut self,
        context: &TriggerContext<'_>,
        table: &str,
        input: TriggerInput,
        attribute: SystemAttribute,
    ) -> Result<Value> {
        if attribute == SystemAttribute::TableOID {
            return context.tuples.table_relation_oid(table).map(Value::Int);
        }
        if let TriggerHeaders::Before(id) = *self {
            *self = TriggerHeaders::Captured {
                old: context.tuples.document_metadata(table, id)?,
                new: None,
            };
        }
        let TriggerHeaders::Captured { old, new } = *self else {
            unreachable!()
        };
        let header = match input {
            TriggerInput::Old => old,
            TriggerInput::New => new,
        };
        Ok(header.map_or(Value::Null, |header| {
            crate::query::document_projection::tuple_value(attribute, header)
        }))
    }
}

impl TriggerVariableResolver<'_> {
    fn record_field(&self, record: &Value, column: &str) -> Result<ResolvedVariable> {
        let metadata = self.columns.get(column);
        let value = match record {
            Value::Null if metadata.is_some() => Value::Null,
            Value::Null => return Err(SQLError::UnknownColumn(column.to_string())),
            Value::Record(fields) => fields
                .iter()
                .find(|(name, _)| name.as_str() == column)
                .map(|(_, value)| value.clone())
                .ok_or_else(|| SQLError::UnknownColumn(column.to_string()))?,
            _ => {
                return Err(SQLError::Routine {
                    sqlstate: "55000".into(),
                    message: "trigger row variable is not assigned yet".into(),
                })
            }
        };
        Ok(ResolvedVariable {
            collation_oid: metadata.and_then(|column| column.collation_oid),
            value,
            declared_type: metadata.map(|column| column.type_name.clone()),
        })
    }
}

impl VariableResolver for TriggerVariableResolver<'_> {
    fn resolve_name(&mut self, _name: &str) -> Result<Option<ResolvedVariable>> {
        Ok(None)
    }

    fn resolve_qualified(&mut self, _: &str, _: &str) -> Result<Option<ResolvedVariable>> {
        Ok(None)
    }

    fn rewrite_internal(&mut self, slot: InternalColumnRef) -> Result<Option<Expr>> {
        let reference = self.predicate.reference(slot)?;
        let record = match reference.input {
            TriggerInput::Old => self.old,
            TriggerInput::New => self.new,
        };
        let selected = match &reference.field {
            TriggerField::Whole => ResolvedVariable {
                value: record.clone(),
                declared_type: Some(ColumnType::Composite((self.row_type)()?).catalog_name()),
                collation_oid: None,
            },
            TriggerField::Declared(column) => self.record_field(record, column)?,
            TriggerField::System(attribute) => ResolvedVariable {
                value: (self.system_attribute)(reference.input, *attribute)?,
                declared_type: Some(attribute.column_type().catalog_name()),
                collation_oid: None,
            },
        };
        Ok(Some(selected.into_expression()))
    }

    fn resolve_param(&mut self, _index: usize) -> Result<Option<ResolvedVariable>> {
        Ok(None)
    }
}

pub(super) fn trigger_column_metadata(
    columns: Vec<uqa_sql::ast::ColumnDef>,
) -> BTreeMap<String, TriggerColumnMetadata> {
    columns
        .into_iter()
        .map(|column| {
            (
                column.name,
                TriggerColumnMetadata {
                    type_name: column.ty.catalog_name(),
                    collation_oid: column.collation_oid,
                },
            )
        })
        .collect()
}

pub(super) fn trigger_record(
    context: &TriggerContext<'_>,
    table: &str,
    doc_id: DocId,
    document: Option<&Document>,
    mask_generated: bool,
) -> Result<Value> {
    let Some(document) = document else {
        return Ok(Value::Null);
    };
    let definitions = context
        .relations
        .try_describe_table(table)
        .map_err(|error| SQLError::Internal(format!("read trigger row type: {error}")))?
        .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
    let mut materialized = document.clone();
    for column in &definitions {
        let unavailable = column.generated.as_ref().is_some_and(|generated| {
            mask_generated || generated.kind == uqa_sql::ast::GeneratedColumnKind::Virtual
        });
        if unavailable {
            materialized.insert(column.name.clone(), Value::Null);
        }
    }
    if definitions.is_empty() {
        return Ok(Value::Record(
            materialized.into_iter().collect::<Vec<_>>().into(),
        ));
    }
    // Only an identity an integer key names says what the key is.
    let fallback_id = if uqa_sql::semantics::key_identity::is_key_document_id(doc_id) {
        i64::try_from(doc_id).map(Value::Int).map_err(|_| {
            SQLError::TypeMismatch(format!("document id {doc_id} exceeds PostgreSQL bigint"))
        })?
    } else {
        Value::Null
    };
    Ok(Value::Record(
        definitions
            .iter()
            .map(|column| {
                let value = materialized.get(&column.name).cloned().unwrap_or_else(|| {
                    if column.primary_key && column.ty.is_integer() {
                        fallback_id.clone()
                    } else {
                        Value::Null
                    }
                });
                (column.name.clone(), value)
            })
            .collect::<Vec<_>>()
            .into(),
    ))
}

pub(super) fn trigger_document(
    context: &TriggerContext<'_>,
    table: &str,
    value: Value,
) -> Result<Option<Document>> {
    let fields = match value {
        Value::Null => return Ok(None),
        Value::Record(fields) => fields,
        _ => {
            return Err(SQLError::Routine {
                sqlstate: "39P01".into(),
                message: "trigger function returned non-composite value".into(),
            })
        }
    };
    let definitions = context
        .relations
        .try_describe_table(table)
        .map_err(|error| SQLError::Internal(format!("read trigger row type: {error}")))?
        .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
    if definitions.is_empty() {
        return Ok(Some(fields.into_iter().collect()));
    }
    let known = definitions
        .iter()
        .map(|column| column.name.as_str())
        .collect::<BTreeSet<_>>();
    if let Some((unknown, _)) = fields
        .iter()
        .find(|(name, _)| !known.contains(name.as_str()))
    {
        return Err(SQLError::UnknownColumn(format!("{table}.{unknown}")));
    }
    let values = fields.into_iter().collect::<BTreeMap<_, _>>();
    let mut document = Document::new();
    for column in definitions {
        let value = values.get(&column.name).cloned().unwrap_or(Value::Null);
        document.insert(column.name.clone(), value);
    }
    Ok(Some(document))
}
