//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project stored fields and transaction metadata through a SQL row type.

use super::{document_changes::DocumentChanges, table_read::TableRead};
use smallvec::SmallVec;
use std::collections::BTreeMap;
use std::sync::Arc;
use uqa_core::{DocId, Value};
use uqa_sql::catalog::table_definition::SharedTableDefinition;
use uqa_sql::schema::columns::SystemAttribute;
use uqa_sql::{ast::ColumnDef, SQLError};
use uqa_storage::{document_store::Document, DocumentMetadata, DocumentStore, StoredDocument};

mod captured;
pub use captured::FilterProjection;

/// The table generation, SQL row description and private changes selected for one command's field reads.
pub struct TableDocumentProjection {
    table: Arc<dyn TableRead>,
    columns: SharedTableDefinition<Vec<ColumnDef>>,
    changes: Option<DocumentChanges>,
}

impl TableDocumentProjection {
    pub fn new(
        table: Arc<dyn TableRead>,
        columns: SharedTableDefinition<Vec<ColumnDef>>,
        changes: Option<DocumentChanges>,
    ) -> Self {
        Self {
            table,
            columns,
            changes,
        }
    }

    pub fn read_fields(
        &self,
        ids: &[DocId],
        fields: &[&str],
    ) -> Result<BTreeMap<DocId, Vec<Value>>, SQLError> {
        let read_persisted = |ids: &[DocId]| {
            read_document_projection(&**self.table.read_documents(), ids, fields, &self.columns)
        };
        let Some(changes) = &self.changes else {
            return read_persisted(ids);
        };
        let mut persisted = SmallVec::<[DocId; 1]>::with_capacity(ids.len());
        let mut private = SmallVec::<[DocId; 1]>::new();
        for &id in ids {
            let presence = changes.change_presence(id).map_err(|error| {
                SQLError::Internal(format!("read private document projection failed: {error}"))
            })?;
            match presence {
                None => persisted.push(id),
                Some(true) => private.push(id),
                Some(false) => {}
            }
        }
        let mut rows = read_persisted(&persisted)?;
        rows.extend(read_document_projection(
            changes,
            &private,
            fields,
            &self.columns,
        )?);
        Ok(rows)
    }
}

/// Read only requested fields and tuple metadata. Complete rows are needed only when a requested virtual generated expression must be evaluated.
pub fn read_document_projection(
    source: &dyn DocumentStore,
    ids: &[DocId],
    fields: &[&str],
    definitions: &[ColumnDef],
) -> Result<BTreeMap<DocId, Vec<Value>>, SQLError> {
    let requested = fields
        .iter()
        .map(|field| (*field).to_string())
        .collect::<Vec<_>>();
    if super::generated::projection_contains_virtual_generated_column(definitions, &requested) {
        let documents = source.get_stored_many(ids).map_err(|error| {
            crate::storage_errors::storage_error("read generated document projection", &error)
        })?;
        return documents
            .into_iter()
            .map(|(id, mut document)| {
                super::generated::materialize_projected_virtual_generated_columns(
                    definitions,
                    document.fields_mut(),
                    &requested,
                )?;
                let values = fields
                    .iter()
                    .map(|field| project_stored_document_column(&document, field, definitions))
                    .collect();
                Ok((id, values))
            })
            .collect();
    }
    let mut rows = source.get_fields_multi(ids, fields).map_err(|error| {
        crate::storage_errors::storage_error("read document projection", &error)
    })?;
    let tuple_fields: SmallVec<[_; 2]> = fields
        .iter()
        .enumerate()
        .filter_map(|(index, field)| tuple_field(field, definitions).map(|read| (index, read)))
        .collect();
    if tuple_fields.is_empty() {
        return Ok(rows);
    }
    for (id, values) in &mut rows {
        if values.len() != fields.len() {
            return Err(SQLError::Internal(format!(
                "document {id} returned {} fields for a {}-field projection",
                values.len(),
                fields.len(),
            )));
        }
        let mut metadata = None;
        for &(index, read) in &tuple_fields {
            values[index] = read_tuple_field(
                source,
                *id,
                fields[index],
                read,
                definitions.is_empty(),
                &mut metadata,
            )?;
        }
    }
    Ok(rows)
}

type TupleField = fn(DocumentMetadata) -> Value;

fn tuple_field(column: &str, definitions: &[ColumnDef]) -> Option<TupleField> {
    tuple_attribute_field(SystemAttribute::from_name(column)?, definitions)
}

fn tuple_attribute_field(
    attribute: SystemAttribute,
    definitions: &[ColumnDef],
) -> Option<TupleField> {
    let read: TupleField = match attribute {
        SystemAttribute::InsertingTransaction => |metadata| {
            metadata
                .tuple_xmin()
                .map_or(Value::Null, |xid| Value::Int(i64::from(xid)))
        },
        SystemAttribute::InsertingCommand | SystemAttribute::DeletingCommand => |metadata| {
            metadata
                .tuple_command_id()
                .map_or(Value::Null, |command| Value::Int(i64::from(command)))
        },
        SystemAttribute::TupleLocation => |metadata| {
            metadata.tuple_location().map_or(Value::Null, |location| {
                Value::TupleIdentifier(location.identifier())
            })
        },
        SystemAttribute::DeletingTransaction | SystemAttribute::TableOID => return None,
    };
    (!definitions
        .iter()
        .any(|definition| definition.name == attribute.name()))
    .then_some(read)
}

fn read_tuple_field(
    source: &dyn DocumentStore,
    id: DocId,
    column: &str,
    read: TupleField,
    dynamic: bool,
    cached: &mut Option<DocumentMetadata>,
) -> Result<Value, SQLError> {
    if dynamic {
        if let Some(value) = source.get_field(id, column).map_err(|error| {
            crate::storage_errors::storage_error(&format!("read dynamic {column} field"), &error)
        })? {
            return Ok(value);
        }
    }
    let metadata = match *cached {
        Some(metadata) => metadata,
        None => {
            let metadata = source
                .get_metadata(id)
                .map_err(|error| {
                    crate::storage_errors::storage_error("read projected tuple metadata", &error)
                })?
                .unwrap_or_default();
            *cached = Some(metadata);
            metadata
        }
    };
    Ok(read(metadata))
}

pub fn projections_use_tuple_metadata(
    columns: &[String],
    definitions: &[uqa_sql::ast::ColumnDef],
) -> bool {
    columns
        .iter()
        .any(|column| tuple_field(column, definitions).is_some())
}

pub fn materialize_tuple_fields(
    document: &mut StoredDocument,
    definitions: &[ColumnDef],
    attributes: impl IntoIterator<Item = SystemAttribute>,
) {
    for attribute in attributes {
        let name = attribute.name();
        if document.fields().contains_key(name) {
            continue;
        }
        if let Some(read) = tuple_attribute_field(attribute, definitions) {
            let value = read(document.metadata());
            document.fields_mut().insert(name.into(), value);
        }
    }
}

pub fn project_document_column(
    document: &Document,
    metadata: DocumentMetadata,
    column: &str,
    definitions: &[uqa_sql::ast::ColumnDef],
) -> Value {
    let Some(read) = tuple_field(column, definitions) else {
        return document.get(column).cloned().unwrap_or(Value::Null);
    };
    if definitions.is_empty() {
        if let Some(value) = document.get(column) {
            return value.clone();
        }
    }
    read(metadata)
}

pub fn project_stored_document_column(
    document: &StoredDocument,
    column: &str,
    definitions: &[uqa_sql::ast::ColumnDef],
) -> Value {
    project_document_column(document.fields(), document.metadata(), column, definitions)
}
