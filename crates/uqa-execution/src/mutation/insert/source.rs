//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Streaming INSERT SELECT row preparation, with scopes bound by the statement owner.
use super::{
    codec::{prepared_insert_spill_schema, push_prepared_insert_spill_row, PreparedInsertSpillRow},
    rows::{prepare_insert_input, route_insert, stage_insert_input},
};
use crate::mutation::{
    assignment::apply_missing_column_defaults,
    conflict::update::InsertConflictLocks,
    constraints::ConstraintStatement,
    identity::{prepare_auto_increment_identity, prepare_insert_identity, InsertIdentityContext},
};
use crate::query::{projection::physical_work_mem_bytes, runtime::QueryRuntimeView, CTEScope};
use std::cell::RefCell;
use uqa_core::memory::{Produced, ProductionVec};
use uqa_sql::{plan::InsertPlan, SQLError, SQLParam};
use uqa_storage::document_store::Document;
mod columns;
#[derive(Clone)]
pub struct InsertSourceContext<'a, S: Clone + 'static> {
    pub rows: MutationPreparationContext<'a, S>,
    pub identities: InsertIdentityContext<'a>,
    pub runtime: QueryRuntimeView<'a>,
}
impl<S: Clone + 'static> Copy for InsertSourceContext<'_, S> {}
pub fn insert_source_expression_rows(
    result: uqa_sql::SQLResult,
) -> Result<Vec<Vec<crate::ScalarExpr>>, SQLError> {
    let values = match result.positional_rows {
        Some(rows) => rows,
        None => result
            .rows
            .into_iter()
            .map(|row| {
                result
                    .columns
                    .iter()
                    .map(|column| {
                        row.get(column).cloned().ok_or_else(|| {
                            SQLError::Internal(format!(
                                "INSERT SELECT result omitted output column `{column}`"
                            ))
                        })
                    })
                    .collect::<Result<Vec<_>, SQLError>>()
            })
            .collect::<Result<Vec<_>, SQLError>>()?,
    };
    Ok(values
        .into_iter()
        .map(|row| row.into_iter().map(crate::ScalarExpr::Literal).collect())
        .collect())
}

pub struct InsertSelectConsumer<S: Clone + 'static> {
    pub state: RefCell<InsertSelectConsumerState<S>>,
    production: uqa_core::memory::OwnedProductionControl,
}

pub struct InsertSelectIdentity {
    pub auto_id_column: Option<String>,
    pub id_column: String,
    pub identity_source: crate::mutation::identity::IdentitySource,
}

pub struct InsertSelectConsumerState<S: Clone + 'static> {
    pub stmt: Produced<InsertPlan>,
    pub params: Produced<Vec<SQLParam>>,
    pub snapshot_scope: CTEScope<S>,
    pub auto_id_column: Option<Produced<String>>,
    pub id_column: Produced<String>,
    pub identity_source: crate::mutation::identity::IdentitySource,
    pub conflict_update_columns: Produced<Vec<String>>,
    columns: Option<columns::InsertSelectColumns>,
    /// Logical source positions in the target tuple's physical attribute order.
    tuple_input_columns: Option<Produced<Vec<usize>>>,
    /// The columns the statement supplies, which its constraint violations show to a role that may not read the table: the target columns the source fills and those `ON CONFLICT DO UPDATE` sets.
    pub supplied_columns: Produced<Vec<String>>,
    /// The catalog name of the relation the statement names.
    pub statement_relation: Produced<String>,
    /// The identity columns whose source values `OVERRIDING USER VALUE` discards.
    pub discarded_identities: uqa_core::memory::OwnedSet<uqa_core::memory::Produced<String>>,
    pub result_width: Option<usize>,
    pub prepared_schema: crate::RowSchema,
    pub prepared_buffer: Option<crate::SpillBuffer>,
    pub conflict_locks: Option<InsertConflictLocks>,
    pub affected: u64,
    pub returning_rows: crate::mutation::returning::ReturningRows,
    pub events: crate::mutation::events::MutationEventQueue,
    pub has_prepared_effect: bool,
    pub has_prepared_auto_identity: bool,
    pub supplied_identities: super::supplied_identities::SuppliedIdentities,
}

pub struct PreparedInsertSelect {
    pub rows: crate::SharedSpill,
    pub conflict_locks: InsertConflictLocks,
    pub affected: u64,
    pub returning_rows: crate::mutation::returning::ReturningRows,
    pub events: crate::mutation::events::MutationEventQueue,
    pub has_prepared_effect: bool,
    pub has_prepared_auto_identity: bool,
    pub supplied_identities: super::supplied_identities::SuppliedIdentities,
}

impl<S: Clone + 'static> InsertSelectConsumer<S> {
    pub fn new(
        services: InsertSourceContext<'_, S>,
        stmt: &InsertPlan,
        params: &[SQLParam],
        snapshot_scope: CTEScope<S>,
        identity: &InsertSelectIdentity,
        conflict_update_columns: &[String],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let stmt = stmt.clone_with_control(control)?;
        let mut captured_params = ProductionVec::new(*control);
        captured_params.reserve(params.len())?;
        for param in params {
            captured_params.push_produced(param.clone_with_control(control)?)?;
        }
        let params = captured_params.finish()?;
        let auto_id_column = identity
            .auto_id_column
            .as_ref()
            .map(|name| control.copy_text(name))
            .transpose()?;
        let id_column = control.copy_text(&identity.id_column)?;
        let mut conflicts = ProductionVec::new(*control);
        conflicts.reserve(conflict_update_columns.len())?;
        for name in conflict_update_columns {
            conflicts.push_produced(control.copy_text(name)?)?;
        }
        let conflict_update_columns = conflicts.finish()?;
        let prepared_schema = prepared_insert_spill_schema();
        Ok(Self {
            production: control.capture(),
            state: RefCell::new(InsertSelectConsumerState {
                stmt,
                params,
                snapshot_scope,
                auto_id_column,
                id_column,
                identity_source: identity.identity_source,
                conflict_update_columns,
                columns: None,
                tuple_input_columns: None,
                supplied_columns: control.finish(Vec::new(), control.empty_reservation())?,
                statement_relation: control.copy_text("")?,
                discarded_identities: uqa_core::memory::OwnedSet::new(),
                result_width: None,
                prepared_schema,
                prepared_buffer: Some(crate::SpillBuffer::new(
                    physical_work_mem_bytes(services.runtime)?.max(1),
                )),
                conflict_locks: Some(InsertConflictLocks::new(&services.rows.referential)),
                affected: 0,
                returning_rows: crate::mutation::returning::ReturningRows::new(services.runtime)?,
                events: crate::mutation::events::MutationEventQueue::default(),
                has_prepared_effect: false,
                has_prepared_auto_identity: false,
                supplied_identities: super::supplied_identities::SuppliedIdentities::default(),
            }),
        })
    }

    pub fn take_prepared(&self) -> Result<PreparedInsertSelect, SQLError> {
        let mut state = self.state.borrow_mut();
        let buffer = state.prepared_buffer.take().ok_or_else(|| {
            SQLError::Internal("INSERT SELECT row consumer was finalized more than once".into())
        })?;
        let rows = buffer
            .into_shared(state.prepared_schema.clone())
            .map_err(crate::query::projection::physical_exec_error)?;
        let conflict_locks = state.conflict_locks.take().ok_or_else(|| {
            SQLError::Internal("INSERT SELECT conflict locks were finalized more than once".into())
        })?;
        Ok(PreparedInsertSelect {
            rows,
            conflict_locks,
            affected: state.affected,
            returning_rows: std::mem::take(&mut state.returning_rows),
            events: std::mem::take(&mut state.events),
            has_prepared_effect: state.has_prepared_effect,
            has_prepared_auto_identity: state.has_prepared_auto_identity,
            supplied_identities: std::mem::take(&mut state.supplied_identities),
        })
    }
}

/// The input tuple after type input, defaults and identity generation, before
/// COPY qualification, partition selection or row triggers.
pub(super) struct InsertTuple {
    pub document: Document,
    input_slot: crate::batch::TupleSlot,
    prepared_auto_identity: Option<(uqa_core::DocId, bool)>,
}

pub(super) struct RoutedInsertInput {
    pub target_table: String,
    document: Document,
    input_slot: crate::batch::TupleSlot,
    identity: (uqa_core::DocId, bool),
}

impl<S: Clone + 'static> InsertSelectConsumer<S> {
    pub fn consume(
        &self,
        services: InsertSourceContext<'_, S>,
        source_row: crate::OwnedPhysicalRow,
        policies: &crate::mutation::policies::MutationPolicies<'_>,
        destination: Option<crate::mutation::returning::ReturningDestination<'_>>,
    ) -> Result<crate::query::consumer::QueryConsumerControl, SQLError> {
        let mut state = self.state.borrow_mut();
        let tuple = state.form_input(&services, source_row)?;
        let routed = state.route(&services, tuple, &self.production.control())?;
        if let Some(input) = state.prepare(&services, routed, policies)? {
            state.stage(&services, input, destination)?;
        }
        Ok(crate::query::consumer::QueryConsumerControl::Continue)
    }
}

impl<S: Clone + 'static> InsertSelectConsumerState<S> {
    fn source_tuple_slot(&self, row: &crate::OwnedPhysicalRow) -> crate::batch::TupleSlot {
        self.tuple_input_columns
            .as_ref()
            .map_or(crate::batch::TupleSlot::Virtual, |positions| {
                row.row.tuple_slot.projection(
                    positions
                        .iter()
                        .map(|&index| row.schema.layout_slots()[index]),
                )
            })
    }

    pub(super) fn form_input(
        &mut self,
        services: &InsertSourceContext<'_, S>,
        source_row: crate::OwnedPhysicalRow,
    ) -> Result<InsertTuple, SQLError> {
        services.runtime.check_cancelled()?;
        let input_slot = self.source_tuple_slot(&source_row);
        let Self {
            stmt,
            params,
            snapshot_scope,
            auto_id_column,
            id_column,
            identity_source,
            columns,
            discarded_identities,
            result_width,
            has_prepared_auto_identity,
            ..
        } = self;
        let rows = services
            .rows
            .with_domain_defaults(stmt.prepared_domain_defaults.as_deref());
        let columns = columns
            .as_ref()
            .ok_or_else(|| {
                SQLError::Internal("INSERT SELECT row consumer was not initialized".into())
            })?
            .as_slice(stmt);
        let result_width = result_width.ok_or_else(|| {
            SQLError::Internal("INSERT SELECT row consumer has no source width".into())
        })?;
        let source_schema = &source_row.schema;
        let source_row = source_row.view();
        let mut document = Document::new();
        for (index, column) in columns.iter().take(result_width).enumerate() {
            if discarded_identities.contains(&column.column) {
                continue;
            }
            if uqa_sql::assignment::columns::generated_column_kind(
                rows.referential.assignment.columns,
                &stmt.table,
                &column.column,
            )?
            .is_some()
            {
                if uqa_sql::semantics::generated_values::insert_has_written_value(stmt, index) {
                    return Err(
                        uqa_sql::semantics::generated_values::generated_column_insert_error(
                            &column.column,
                        ),
                    );
                }
                continue;
            }
            let value = source_row
                .value_at(index)
                .cloned()
                .unwrap_or(uqa_core::Value::Null);
            let value = crate::mutation::assignment::coerce_mutation_assignment(
                rows.referential.assignment,
                snapshot_scope,
                crate::mutation::assignment::MutationAssignmentTarget {
                    table: &stmt.table,
                    target: column,
                    current: document.get(&column.column),
                    final_column_write: !columns[index + 1..]
                        .iter()
                        .any(|next| next.column == column.column),
                    action: "INSERT SELECT",
                    new_row: true,
                },
                value,
                source_schema.column_types()[index].as_ref(),
                None,
                params,
            )?;
            document.insert(column.column.clone(), value);
        }
        apply_missing_column_defaults(
            rows.referential.assignment,
            &stmt.table,
            &mut document,
            params,
        )?;
        let prepared_auto_identity = prepare_auto_increment_identity(
            services.identities,
            &stmt.table,
            id_column,
            *identity_source,
            auto_id_column.as_ref().map(|name| name.as_str()),
            &mut document,
            "prepare INSERT SELECT identity",
        )?;
        *has_prepared_auto_identity |= prepared_auto_identity.is_some();
        Ok(InsertTuple {
            document,
            input_slot,
            prepared_auto_identity,
        })
    }

    pub(super) fn route(
        &self,
        services: &InsertSourceContext<'_, S>,
        tuple: InsertTuple,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<RoutedInsertInput, SQLError> {
        let Self {
            stmt,
            params,
            id_column,
            identity_source,
            statement_relation,
            supplied_columns,
            ..
        } = self;
        let InsertTuple {
            mut document,
            input_slot,
            prepared_auto_identity,
        } = tuple;
        let rows = services
            .rows
            .with_domain_defaults(stmt.prepared_domain_defaults.as_deref());
        let statement = ConstraintStatement::new(statement_relation, supplied_columns);
        let target_table = route_insert(&rows, stmt, statement, &document, params, control)?;
        let insert_identity = match prepared_auto_identity {
            Some(identity) => identity,
            None => prepare_insert_identity(
                services.identities,
                &target_table,
                id_column,
                *identity_source,
                None,
                &mut document,
                "prepare INSERT SELECT identity",
            )?,
        };
        Ok(RoutedInsertInput {
            target_table,
            document,
            input_slot,
            identity: insert_identity,
        })
    }

    pub(super) fn prepare(
        &mut self,
        services: &InsertSourceContext<'_, S>,
        routed: RoutedInsertInput,
        policies: &crate::mutation::policies::MutationPolicies<'_>,
    ) -> Result<Option<PreparedInsertSpillRow>, SQLError> {
        let locks = self.conflict_locks.as_mut().ok_or_else(|| {
            SQLError::Internal("INSERT SELECT conflict locks are unavailable".into())
        })?;
        prepare_insert_input(
            &services
                .rows
                .with_domain_defaults(self.stmt.prepared_domain_defaults.as_deref()),
            &self.stmt,
            ConstraintStatement::new(&self.statement_relation, &self.supplied_columns),
            policies,
            &self.params,
            &self.snapshot_scope,
            &self.id_column,
            self.identity_source,
            routed.target_table,
            routed.document,
            &routed.input_slot,
            routed.identity,
            locks,
        )
    }

    pub(super) fn stage(
        &mut self,
        services: &InsertSourceContext<'_, S>,
        input: PreparedInsertSpillRow,
        destination: Option<crate::mutation::returning::ReturningDestination<'_>>,
    ) -> Result<(), SQLError> {
        let staged = stage_insert_input(
            &services
                .rows
                .with_domain_defaults(self.stmt.prepared_domain_defaults.as_deref()),
            &self.stmt,
            ConstraintStatement::new(&self.statement_relation, &self.supplied_columns),
            &self.params,
            &self.snapshot_scope,
            &self.conflict_update_columns,
            input,
        )?;
        if let Some(row) = staged.returning {
            self.returning_rows.push_to(row, destination)?;
        }
        self.events
            .append_after_rows(staged.after_row_events, &services.rows.referential.triggers)?;
        self.supplied_identities
            .note(&staged.target_table, &staged.prepared);
        push_prepared_insert_spill_row(
            self.prepared_buffer.as_mut().ok_or_else(|| {
                SQLError::Internal("INSERT SELECT prepared buffer is unavailable".into())
            })?,
            &self.prepared_schema,
            PreparedInsertSpillRow {
                target_table: staged.target_table,
                document: std::sync::Arc::unwrap_or_clone(staged.document),
                conflict: staged.prepared,
            },
        )?;
        if staged.prepared_effect {
            self.affected += 1;
            self.has_prepared_effect = true;
        }
        Ok(())
    }
}

use crate::mutation::preparation::MutationPreparationContext;

pub mod binding;
