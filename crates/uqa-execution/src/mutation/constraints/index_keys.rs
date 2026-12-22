//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Predicate-aware unique index probes and runtime key values.

use super::ConstraintContext;
use crate::mutation::{
    candidate_ids::{visit_identity_pages, CandidateIds, CapturedCandidateIds},
    row_membership::PhysicalRowBuffer,
};
use uqa_sql::catalog::{collations::KeyCollations, index::EnforcedKey};

use crate::catalog::index::ordered::{comparison_order, IndexEquality};
use uqa_core::{DocId, Value};
use uqa_sql::{ast::Expr, SQLError};
use uqa_storage::document_store::Document;

#[derive(Clone, Copy)]
pub struct IndexExpressionContext<'a> {
    pub catalog: &'a dyn uqa_sql::semantics::conflict::ConflictCatalog,
    pub values: Option<&'a (dyn uqa_sql::expr::SQLValueCatalog + Send + Sync)>,
    pub expressions: &'a dyn uqa_sql::semantics::partition::PartitionExpressions,
    pub control: uqa_core::memory::ProductionControl<'a>,
}
impl<'a> ConstraintContext<'a> {
    pub fn index_expressions(self) -> IndexExpressionContext<'a> {
        IndexExpressionContext {
            catalog: self.catalog,
            values: Some(self.values),
            expressions: self.partitions.expressions,
            control: uqa_core::memory::ProductionControl::uncontrolled(),
        }
    }
}

impl<'a> IndexExpressionContext<'a> {
    #[must_use]
    pub fn with_control(mut self, control: uqa_core::memory::ProductionControl<'a>) -> Self {
        self.control = control;
        self
    }
}

/// A failed read of the changes a command staged.
pub(crate) fn changes_error(error: uqa_storage::StorageBackendError) -> SQLError {
    crate::storage_errors::storage_error("read command changes", &error)
}

pub fn index_predicate_accepts(
    context: IndexExpressionContext<'_>,
    table: &str,
    predicate: Option<&Expr>,
    document: &Document,
) -> Result<bool, SQLError> {
    let Some(predicate) = predicate else {
        return Ok(true);
    };
    let columns = context
        .catalog
        .try_describe_table(table)
        .map_err(|error| SQLError::Internal(format!("index predicate columns: {error}")))?
        .ok_or_else(|| SQLError::UnknownTable(table.into()))?;
    let ty = context.catalog.relation_row_type(table)?;
    let schema = uqa_sql::schema::indexes::row_schema(table, &columns, ty.as_ref())?;
    let result = context
        .expressions
        .evaluate_row(predicate, document, &schema, &[])?;
    uqa_sql::expr::truthy(&result)
}

pub fn index_key_values(
    context: IndexExpressionContext<'_>,
    table: &str,
    keys: &[uqa_sql::ast::IndexKey],
    document: &Document,
) -> Result<Vec<Value>, SQLError> {
    if keys.iter().all(|key| key.column().is_some()) {
        return Ok(keys
            .iter()
            .map(|key| {
                document
                    .get(key.column().expect("column key"))
                    .cloned()
                    .unwrap_or(Value::Null)
            })
            .collect());
    }
    let columns = context
        .catalog
        .try_describe_table(table)
        .map_err(SQLError::Internal)?
        .ok_or_else(|| SQLError::UnknownTable(table.into()))?;
    let ty = context.catalog.relation_row_type(table)?;
    let schema = uqa_sql::schema::indexes::row_schema(table, &columns, ty.as_ref())?;
    keys.iter()
        .map(|key| match key {
            uqa_sql::ast::IndexKey::Column(column) => {
                Ok(document.get(column).cloned().unwrap_or(Value::Null))
            }
            uqa_sql::ast::IndexKey::Expression(expression) => {
                context
                    .expressions
                    .evaluate_row(expression, document, &schema, &[])
            }
        })
        .collect()
}

pub(super) fn participates(key: &EnforcedKey, values: &[Value]) -> bool {
    key.kind != uqa_sql::ast::TableKeyConstraintKind::Unique
        || key.nulls_not_distinct
        || !values.iter().any(|value| matches!(value, Value::Null))
}

pub trait EnforcedKeyExecution {
    fn comparison_values<'v>(
        &self,
        context: ConstraintContext<'_>,
        values: &'v [Value],
    ) -> Result<std::borrow::Cow<'v, [Value]>, SQLError>;
    fn values(
        &self,
        context: ConstraintContext<'_>,
        table: &str,
        document: &Document,
    ) -> Result<Option<Vec<Value>>, SQLError>;
    fn find_conflict(
        &self,
        context: ConstraintContext<'_>,
        table: &str,
        values: &[Value],
        ignored: Option<DocId>,
    ) -> Result<Option<DocId>, SQLError>;
}
impl EnforcedKeyExecution for EnforcedKey {
    fn comparison_values<'v>(
        &self,
        context: ConstraintContext<'_>,
        values: &'v [Value],
    ) -> Result<std::borrow::Cow<'v, [Value]>, SQLError> {
        if self.equality_collations.is_empty() {
            return Ok(std::borrow::Cow::Borrowed(values));
        }
        crate::distinct::key_equality_values(
            values,
            &self.equality_collations,
            Some(context.values),
            &context.indexes.index_key_control()?.control(),
        )
    }

    fn values(
        &self,
        context: ConstraintContext<'_>,
        table: &str,
        document: &Document,
    ) -> Result<Option<Vec<Value>>, SQLError> {
        if !index_predicate_accepts(
            context.index_expressions(),
            table,
            self.predicate.as_deref(),
            document,
        )? {
            return Ok(None);
        }
        let values = index_key_values(context.index_expressions(), table, &self.keys, document)?;
        Ok(participates(self, &values).then_some(values))
    }

    fn find_conflict(
        &self,
        context: ConstraintContext<'_>,
        table: &str,
        values: &[Value],
        ignored: Option<DocId>,
    ) -> Result<Option<DocId>, SQLError> {
        if comparison_order(&self.key_order, &self.key_types) {
            let local = local_index(self, context, table)?;
            let production = context.indexes.index_key_control()?;
            let equality = IndexEquality::for_key(self, context.values, production.control())?;
            return equality.matching(context.indexes, table, &local, values, ignored);
        }
        if ignored.is_some() && values.iter().any(uqa_sql::expr::value_comparison_can_fail) {
            return find_conflict_by_comparison(self, context, table, values, ignored);
        }
        // A catalog-backed composite key has its complete tuple in both the stored index and the command cache. Column-only probes would repeatedly read every row sharing a prefix. Descriptors not yet attached to an index retain the evaluated column path.
        if crate::catalog::index::physical::key_requires_tuple(
            &self.keys,
            self.index_catalog.is_some(),
            &self.equality_collations,
        ) {
            let selected = self.comparison_values(context, values)?;
            return find_physical_conflict(self, context, table, &selected, ignored);
        }
        if !self.equality_collations.is_empty() {
            return find_conflict_by_comparison(self, context, table, values, ignored);
        }
        // A deferred index may currently hold more than one live row for
        // the same key. Skip the current tuple while traversing its matches.
        if self.predicate.is_none() && !(self.deferrability.is_deferrable() && ignored.is_some()) {
            return context
                .indexes
                .find_conflict(table, &self.columns, values)
                .map(|id| id.filter(|id| Some(*id) != ignored));
        }
        find_filtered_conflict(self, context, table, values, ignored)
    }
}

pub(crate) fn capture_index_candidates(
    context: ConstraintContext<'_>,
    table: &str,
    key: &uqa_storage::ValueIndexKey,
    predicate: &uqa_core::Predicate,
) -> Result<Option<CapturedCandidateIds>, SQLError> {
    let mut ids = CandidateIds::new(
        context.memory.work_mem_bytes()?,
        context.cancellation.clone(),
    );
    if !context
        .indexes
        .visit_value_index_key(table, key, predicate, &mut |id| ids.push(0, id))?
    {
        return Ok(None);
    }
    ids.finish().map(Some)
}

fn find_physical_conflict(
    key: &EnforcedKey,
    context: ConstraintContext<'_>,
    table: &str,
    values: &[Value],
    ignored: Option<DocId>,
) -> Result<Option<DocId>, SQLError> {
    let key = uqa_storage::ValueIndexKey::Index(local_index(key, context, table)?.physical_key);
    let indexed = capture_index_candidates(
        context,
        table,
        &key,
        &uqa_core::Predicate::Equals(Value::Row(values.to_vec().into())),
    )?
    .ok_or_else(|| SQLError::Internal(format!("missing physical index {key:?}")))?;
    let uqa_storage::ValueIndexKey::Index(physical_key) = &key else {
        unreachable!("tuple index has a physical identity")
    };
    let mut staged = CandidateIds::new(
        context.memory.work_mem_bytes()?,
        context.cancellation.clone(),
    );
    let changes = context.indexes.visit_staged_expression_matches(
        table,
        physical_key,
        values,
        &mut |id| staged.push(0, id),
    )?;
    let staged = staged.finish()?;
    for row in indexed.read_rows()? {
        let (_, id) = row?;
        if Some(id) != ignored
            && !changes.contains_change(id).map_err(changes_error)?
            && context.reads.get_document(table, id)?.is_some()
        {
            return Ok(Some(id));
        }
    }
    // Command-frame order, including memory and spilled entries, is retained rather than sorting this second probe.
    for row in staged.read_rows()? {
        let (_, id) = row?;
        if Some(id) != ignored {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn find_filtered_conflict(
    key: &EnforcedKey,
    context: ConstraintContext<'_>,
    table: &str,
    values: &[Value],
    ignored: Option<DocId>,
) -> Result<Option<DocId>, SQLError> {
    let mut ids = PhysicalRowBuffer::new(
        context.memory.work_mem_bytes()?,
        context.cancellation.clone(),
        "filtered index candidates",
    );
    let indexed = match key.columns.first().zip(values.first()) {
        Some((column, value)) => context.indexes.visit_value_index_key(
            table,
            &uqa_storage::ValueIndexKey::Column(column.clone()),
            &if matches!(value, Value::Null) {
                uqa_core::Predicate::IsNull
            } else {
                uqa_core::Predicate::Equals(value.clone())
            },
            &mut |id| ids.insert("", id),
        )?,
        None => false,
    };
    if !indexed {
        visit_identity_pages(
            context.cancellation,
            |after, limit, control| {
                context
                    .reads
                    .live_table_doc_id_page(table, after, limit, control)
            },
            &mut |id| ids.insert("", id),
        )?;
    }
    context
        .indexes
        .visit_staged_matches(table, &key.columns, values, &mut |id| ids.insert("", id))?;
    let ids = ids.finish()?;
    let mut found = None;
    ids.visit(&mut |_, id| {
        if Some(id) != ignored {
            if let Some(document) = context.reads.get_document(table, id)? {
                if let Some(actual) = key.values(context, table, &document)? {
                    if key_values_equal(&actual, values, context.values)? {
                        found = Some(id);
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    })?;
    Ok(found)
}

fn find_conflict_by_comparison(
    key: &EnforcedKey,
    context: ConstraintContext<'_>,
    table: &str,
    values: &[Value],
    ignored: Option<DocId>,
) -> Result<Option<DocId>, SQLError> {
    // A probe would compare the excluded row with its own key before applying its identity filter. Only other visible rows participate in this uniqueness check; rewrite validation separately compares any retained old index entry.
    let production = context.indexes.index_key_control()?;
    let equality = IndexEquality::for_key(key, context.values, production.control())?;
    let ids = crate::mutation::candidate_ids::CandidateIds::from_pages(
        context.memory.work_mem_bytes()?,
        context.cancellation,
        |after, limit, control| {
            context
                .reads
                .live_table_doc_id_page(table, after, limit, control)
        },
    )?;
    for row in ids.read_rows()? {
        let (_, id) = row?;
        if Some(id) == ignored {
            continue;
        }
        let Some(document) = context.reads.get_document(table, id)? else {
            continue;
        };
        if let Some(actual) = key.values(context, table, &document)? {
            if equality.equal(&actual, values)? {
                return Ok(Some(id));
            }
        }
    }
    Ok(None)
}

pub(crate) fn key_values_equal(
    left: &[Value],
    right: &[Value],
    catalog: &dyn uqa_sql::expr::SQLValueCatalog,
) -> Result<bool, SQLError> {
    key_values_equal_with_collations(
        left,
        right,
        &KeyCollations::default(),
        catalog,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
}

pub(crate) fn key_values_equal_with_collations(
    left: &[Value],
    right: &[Value],
    collations: &KeyCollations,
    catalog: &dyn uqa_sql::expr::SQLValueCatalog,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<bool, SQLError> {
    for (position, (left, right)) in left.iter().zip(right).enumerate() {
        let ordering = if let Some(oid) = collations.get(position) {
            uqa_sql::expr::compare_typed_values_with_catalog_and_collation(
                left,
                right,
                oid,
                control,
                Some(catalog),
            )?
        } else {
            uqa_sql::expr::compare_typed_values_with_enum_catalog(
                left,
                right,
                control,
                Some(catalog),
                None,
            )?
        };
        if !ordering.is_eq() {
            return Ok(false);
        }
    }
    Ok(left.len() == right.len())
}

fn local_index(
    index: &EnforcedKey,
    context: ConstraintContext<'_>,
    table: &str,
) -> Result<uqa_sql::catalog::index::IndexCatalogIdentity, SQLError> {
    let identity = index
        .index_catalog
        .as_ref()
        .ok_or_else(|| SQLError::Internal("unique index has no physical identity".into()))?;
    let local_keys = context
        .catalog
        .enforced_keys(table)
        .map_err(SQLError::Internal)?;
    let identity = local_keys
        .iter()
        .find(|key| {
            key.index_catalog.as_ref().is_some_and(|candidate| {
                candidate.identity.object_id == identity.identity.object_id
            }) || key.index_ancestors.contains(&identity.identity.object_id)
        })
        .and_then(|key| key.index_catalog.as_ref())
        .ok_or_else(|| SQLError::Internal("partition arbiter has no local index".into()))?;
    Ok(identity.clone())
}
