//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Validate B-tree key comparisons before publishing a candidate row.

use super::{index_key_values, index_predicate_accepts, PhysicalIndexDefinitions};
use crate::catalog::index::ordered::IndexEquality;
use crate::mutation::candidate_ids::{CandidateIds, CapturedCandidateIds};
use crate::mutation::constraints::{
    index_keys::{capture_index_candidates, changes_error},
    ConstraintContext,
};
use uqa_core::{DocId, Predicate, Value};
use uqa_sql::{ast::IndexKey, SQLError};
use uqa_storage::{document_store::Document, ValueIndexKey};

impl PhysicalIndexDefinitions {
    pub fn validate_key_comparisons(
        &self,
        context: ConstraintContext<'_>,
        table: &str,
        document: &Document,
        ignored_doc_id: Option<DocId>,
    ) -> Result<(), SQLError> {
        let mut columns = None;
        for ((_, physical_key), index) in &self.indexes {
            let declared = index.uses_comparator();
            if index.table != table
                || index.method != Some(super::BTREE.oid)
                || !(declared
                    || index
                        .definition
                        .key_types
                        .iter()
                        .any(uqa_sql::expr::type_comparison_can_fail))
            {
                continue;
            }
            let predicate = index.definition.predicate.as_deref();
            let production = context.indexes.index_key_control()?;
            let control = production.control();
            let expressions = context.index_expressions().with_control(control);
            if !index_predicate_accepts(expressions, table, predicate, document)? {
                continue;
            }
            let values = index_key_values(expressions, table, &index.keys, document)?;
            let collations = index.bound_collations(expressions, &mut columns)?;
            // A raw posting can omit an equivalent leading key. Its suffix still needs to run any fallible SQL comparison.
            let equality = IndexEquality::new(
                Some(&index.name),
                &index.definition.key_types,
                &index.definition.column_order,
                &collations,
                context.values,
                control,
            )?;
            if declared {
                let binding = index.definition.catalog.as_ref().ok_or_else(|| {
                    SQLError::Internal("missing comparison index identity".into())
                })?;
                equality.matching(context.indexes, table, binding, &values, ignored_doc_id)?;
                continue;
            }
            let probe = collations
                .is_empty()
                .then(|| raw_probe(physical_key, &index.keys, &values))
                .flatten();
            let candidates = comparison_candidates(context, table, probe, ignored_doc_id)?;
            let changes = context
                .reads
                .command_overlay_changes(table)?
                .unwrap_or_default();
            let mut changed = changes.changes().peekable();
            let mut candidates = candidates.read_rows()?.peekable();
            // The candidates and the changed rows in identity order, each identity once.
            loop {
                let next_changed = match changed.peek() {
                    Some(Ok((id, _))) => Some(*id),
                    Some(Err(_)) => {
                        let Some(Err(error)) = changed.next() else {
                            unreachable!("a peeked failure");
                        };
                        return Err(changes_error(error));
                    }
                    None => None,
                };
                let next_candidate = match candidates.peek() {
                    Some(Ok((_, id))) => Some(*id),
                    Some(Err(_)) => {
                        return Err(candidates.next().expect("peeked candidate").unwrap_err());
                    }
                    None => None,
                };
                let id = match (next_candidate, next_changed) {
                    (None, None) => break,
                    (Some(candidate), Some(changed_id)) if changed_id < candidate => {
                        changed.next();
                        changed_id
                    }
                    (Some(candidate), next_changed) => {
                        candidates.next();
                        if next_changed == Some(candidate) {
                            changed.next();
                        }
                        candidate
                    }
                    (None, Some(changed_id)) => {
                        changed.next();
                        changed_id
                    }
                };
                if ignored_doc_id == Some(id) {
                    continue;
                }
                let Some(stored) = context.reads.get_document(table, id)? else {
                    continue;
                };
                if index_predicate_accepts(expressions, table, predicate, &stored)? {
                    equality.equal(
                        &index_key_values(expressions, table, &index.keys, &stored)?,
                        &values,
                    )?;
                }
            }
        }
        Ok(())
    }
}

fn comparison_candidates(
    context: ConstraintContext<'_>,
    table: &str,
    probe: Option<(ValueIndexKey, Predicate)>,
    ignored: Option<DocId>,
) -> Result<CapturedCandidateIds, SQLError> {
    // Schema validation compares an existing row only with other rows. An index probe would compare the row with its own entry before that identity could be excluded.
    if let Some((key, predicate)) = probe.filter(|_| ignored.is_none()) {
        if let Some(candidates) = capture_index_candidates(context, table, &key, &predicate)? {
            return Ok(candidates);
        }
    }
    CandidateIds::from_pages(
        context.memory.work_mem_bytes()?,
        context.cancellation,
        |after, limit, control| {
            context
                .reads
                .live_table_doc_id_page(table, after, limit, control)
        },
    )
}

fn raw_probe(
    physical_key: &str,
    keys: &[IndexKey],
    values: &[Value],
) -> Option<(ValueIndexKey, Predicate)> {
    if keys.iter().any(|key| key.column().is_none()) {
        return Some((
            ValueIndexKey::Index(physical_key.to_owned()),
            Predicate::Equals(Value::Row(values.to_vec().into())),
        ));
    }
    let first = keys.first()?.column()?;
    let probe = match values.first()? {
        Value::Null => Predicate::IsNull,
        value => Predicate::Equals(value.clone()),
    };
    Some((ValueIndexKey::Column(first.to_owned()), probe))
}

use super::super::value::{ComparisonSnapshot, PreparedValueChange, ValueIndexes};
use uqa_sql::{ast::ColumnDef, expr::SQLValueCatalog};
use uqa_storage::read_control::StorageReadControl;

/// Detached orders for the exact version of an index's evaluated key map.
#[derive(Default)]
pub struct ComparisonOrders<'a>(Vec<(&'a super::PreparedIndex, ValueIndexKey, ComparisonSnapshot)>);

impl PhysicalIndexDefinitions {
    pub fn capture_orders<'a>(
        &'a self,
        table: &'a str,
        indexes: &ValueIndexes,
    ) -> ComparisonOrders<'a> {
        ComparisonOrders(
            self.btree_indexes(table)
                .filter(|(_, index)| index.uses_comparator())
                .filter_map(|(key, index)| {
                    let field = ValueIndexKey::Index(key.clone());
                    let order = indexes.get(&field)?.active_order()?;
                    Some((index, field, order))
                })
                .collect(),
        )
    }
}

impl ComparisonOrders<'_> {
    pub fn prepare<'a>(
        self,
        id: DocId,
        new: Option<&'a std::collections::BTreeMap<ValueIndexKey, Value>>,
        columns: &[ColumnDef],
        catalog: &dyn SQLValueCatalog,
        control: &StorageReadControl,
    ) -> Result<PreparedValueChange<'a>, SQLError> {
        let mut pending = PreparedValueChange::new(id, new);
        for (index, field, source) in self.0 {
            let collations = index.collations(columns);
            let equality = IndexEquality::new(
                Some(&index.name),
                &index.definition.key_types,
                &index.definition.column_order,
                &collations,
                catalog,
                control.production_control(),
            )?;
            let driver = equality.tree(control)?;
            let value = new
                .map(|values| {
                    values.get(&field).ok_or_else(|| {
                        SQLError::Internal(format!("missing replacement tuple for {field}"))
                    })
                })
                .transpose()?;
            pending
                .orders
                .insert(field, source.prepare(&driver, id, value)?);
        }
        Ok(pending)
    }
}
