//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Freeze target membership on the read generation before opening the write overlay.

use super::{CandidateIds, CapturedCandidateIds};
use crate::physical::physical_exec_error;
use crate::query::{
    index_candidates::{
        column_domain, column_equality, column_position, IndexCandidates, ScalarCandidates,
    },
    sources::SourceContext,
    CTEScope, SelectedIds,
};
use crate::{RowSchema, SharedSpill};
use uqa_core::memory::ProductionControl;
use uqa_sql::{ast::BinaryOp, SQLError, SQLParam, ScalarExpr};

pub(in crate::mutation) struct TargetSelection<'a> {
    pub tables: &'a [String],
    pub qualifier: &'a str,
    pub predicate: Option<&'a ScalarExpr>,
    pub params: &'a [SQLParam],
    pub joined: Option<&'a SharedSpill>,
    pub filters_target: bool,
}

impl TargetSelection<'_> {
    /// Only a complete qualification can replace the row loop's test. Subqueries and joined inputs keep the original qualification and lock recheck even after a successful lookup.
    pub(in crate::mutation) fn capture<S: Clone + Send + Sync + 'static>(
        &self,
        context: &SourceContext<'_, S>,
        ctes: &CTEScope<S>,
        bytes: usize,
    ) -> Result<(CapturedCandidateIds, bool), SQLError> {
        let resources = context.ctes.production_resources()?;
        let control = resources.control();
        let cancellation = context.scans.runtime.cancellation;
        let mut candidates = CandidateIds::new(bytes / 2, cancellation.clone());
        // Volatile callbacks can observe earlier effects in command order. A policy must run before a user predicate can affect visibility.
        let stable = match self.predicate {
            Some(filter) if !self.filters_target
                && !uqa_sql::semantics::volatility::scalar_in_scope_contains_volatile_function_with_control(
                    context.volatility,
                    filter,
                    ctes.scalar_subqueries(),
                    &|name| ctes.rows.contains_key(name),
                    &control,
                )? => Some(filter),
            _ => None,
        };
        let complete = stable.filter(|_| {
            self.joined.is_none() && ctes.rows.is_empty() && ctes.scalar_subqueries().is_empty()
        });
        let tables = context.scans.tables;
        for (ordinal, table) in self.tables.iter().enumerate() {
            if let Some(filter) = complete {
                crate::query::block::where_filter::visit_where_doc_ids(
                    context,
                    table,
                    self.qualifier,
                    filter,
                    self.params,
                    ctes,
                    &mut |id| candidates.push(ordinal, id),
                )?;
                continue;
            }
            let source = tables.table(table)?;
            let mut observation =
                crate::serializable::SerializableScan::new(tables.serializable_read(table)?);
            let changes = tables.command_overlay_changes(table)?.unwrap_or_default();
            if let Some(filter) = stable {
                let columns = source.column_definitions();
                let lookups = IndexCandidates {
                    reads: tables,
                    table,
                    columns: &columns,
                    visible: &str::to_owned,
                    params: self.params,
                    command_visible: true,
                    cancellation,
                    bytes: bytes / 4,
                };
                if let Some(ids) =
                    self.restrict(filter, &lookups, source.maps_integer_keys(), &control)?
                {
                    let ordered =
                        ids.into_heap_order(source.as_ref(), Some(&changes), bytes / 2)?;
                    for id in ordered.cursor() {
                        let id = id?;
                        observation.observe_row(id)?;
                        candidates.push(ordinal, id)?;
                    }
                    continue;
                }
            }
            observation.observe_relation()?;
            candidates.capture_table(ordinal, source.read_documents().as_ref(), &changes)?;
        }
        Ok((candidates.finish()?, complete.is_some()))
    }

    fn restrict(
        &self,
        filter: &ScalarExpr,
        lookups: &IndexCandidates<'_>,
        maps_integer_keys: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Option<SelectedIds>, SQLError> {
        let target = RowSchema::with_column_metadata(
            Some(self.qualifier),
            lookups.columns.iter().map(|column| {
                (
                    column.name.clone(),
                    Some(column.ty.clone()),
                    column.collation_oid,
                )
            }),
        );
        let mut selected = None;
        uqa_sql::semantics::visit_filter_parts_with_control(filter, control, &mut |term| {
            let ScalarExpr::Binary {
                op: BinaryOp::Equal,
                lhs,
                rhs,
            } = term
            else {
                return Ok(());
            };
            for (column, value) in [(lhs, rhs), (rhs, lhs)] {
                if selected.is_some() {
                    break;
                }
                let Some(slot) = column_position(column, &target) else {
                    continue;
                };
                let Some(domain) = column_domain(&target, slot) else {
                    continue;
                };
                if self
                    .joined
                    .is_some_and(|rows| column_position(column, rows.row_schema()).is_some())
                {
                    continue;
                }
                if matches!(
                    value.as_ref(),
                    ScalarExpr::Literal(_)
                        | ScalarExpr::TypedLiteral { .. }
                        | ScalarExpr::RetainedLiteral(_)
                        | ScalarExpr::Param(_)
                ) {
                    selected = target_ids(lookups, term, maps_integer_keys)?;
                } else if let Some(rows) = self.joined {
                    let Some(key) = column_position(value, rows.row_schema()) else {
                        continue;
                    };
                    if column_position(value, &target).is_none()
                        && column_domain(rows.row_schema(), key) == Some(domain)
                    {
                        if let Some(field) = target.public_name(slot) {
                            selected = self.joined_ids(
                                lookups,
                                maps_integer_keys,
                                rows,
                                key,
                                field,
                                control,
                            )?;
                        }
                    }
                }
            }
            Ok(())
        })?;
        Ok(selected)
    }

    /// Capture the union, including duplicate source keys, before applying any row effect. A single unsupported key invalidates the entire restriction.
    fn joined_ids(
        &self,
        lookups: &IndexCandidates<'_>,
        maps_integer_keys: bool,
        rows: &SharedSpill,
        key: usize,
        field: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<SelectedIds>, SQLError> {
        let mut complete = true;
        let selected = SelectedIds::capture_visit(lookups.bytes, lookups.cancellation, |visit| {
            for row in rows.read_rows().map_err(physical_exec_error)? {
                control.check()?;
                let row = row.map_err(physical_exec_error)?;
                let value = row.view().value_at(key).ok_or_else(|| {
                    SQLError::Internal("mutation source key is outside its row".into())
                })?;
                if matches!(value, uqa_core::Value::Null) {
                    continue;
                }
                let term = column_equality(self.qualifier, field, value, control)?;
                let Some(selected) = target_ids(lookups, &term, maps_integer_keys)? else {
                    complete = false;
                    break;
                };
                for id in selected.cursor() {
                    visit(id?)?;
                }
            }
            Ok(())
        })?;
        Ok(complete.then_some(selected))
    }
}

fn target_ids(
    lookups: &IndexCandidates<'_>,
    term: &ScalarExpr,
    maps_integer_keys: bool,
) -> Result<Option<SelectedIds>, SQLError> {
    Ok(lookups
        .target_ids(term, maps_integer_keys)?
        .map(|ids| match ids {
            ScalarCandidates::Keys(ids) | ScalarCandidates::Index(ids) => ids,
        }))
}
