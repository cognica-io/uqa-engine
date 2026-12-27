//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog, routine, and transaction capabilities for trigger execution.
use super::DeferredConstraintTriggerEvent;
use crate::{
    catalog::context::CatalogContext,
    query::runtime::QueryRuntimeView,
    routines::{context::RoutineExpressions, TriggerRoutineContext},
};
use uqa_sql::{
    ast::{ColumnDef, ColumnType, TriggerEvent, TriggerTiming},
    catalog::events::{ResolvedTrigger, StoredTrigger},
    semantics::{partition::PartitionCatalog, referential::ReferentialCatalog},
    SQLError,
};

/// Trigger definitions and relation row types observed by the active command.
pub trait TriggerCatalog {
    /// Whether an INSERT trigger declares a NEW transition table, including disabled triggers.
    fn insert_declares_transition_table(&self, table: &str) -> Result<bool, SQLError>;
    fn has_row_triggers(&self, table: &str, event: TriggerEvent) -> Result<bool, SQLError>;
    fn trigger_relation_definitions(&self, table: &str) -> Result<Vec<ColumnDef>, SQLError>;
    fn rule_relation_columns(&self, table: &str) -> Result<Vec<(String, ColumnType)>, SQLError> {
        Ok(self
            .trigger_relation_definitions(table)?
            .into_iter()
            .map(|column| (column.name, column.ty))
            .collect())
    }
    fn triggers_for(
        &self,
        table: &str,
        timing: TriggerTiming,
        event: TriggerEvent,
        row: bool,
        updated_columns: &[String],
    ) -> Result<Vec<StoredTrigger>, SQLError>;
    /// The row triggers of `table` for a timing and an event, whatever replication role fires them. `None` includes every UPDATE column restriction; a statement resolves definitions once and applies the role at each firing.
    fn row_trigger_definitions(
        &self,
        table: &str,
        timing: TriggerTiming,
        event: TriggerEvent,
        updated_columns: Option<&[String]>,
    ) -> Result<Vec<StoredTrigger>, SQLError> {
        Ok(self
            .resolve_triggers(table, timing, event, true, updated_columns)?
            .into_iter()
            .map(|selected| selected.trigger)
            .collect())
    }

    fn resolve_triggers(
        &self,
        table: &str,
        timing: TriggerTiming,
        event: TriggerEvent,
        row: bool,
        updated_columns: Option<&[String]>,
    ) -> Result<Vec<ResolvedTrigger>, SQLError>;

    /// Evaluate the stored partition constraint against the tuple just returned by a trigger.
    fn trigger_partition_accepts_row(
        &self,
        table: &str,
        row: &uqa_storage::document_store::Document,
    ) -> Result<bool, SQLError>;

    fn has_trigger_definition(
        &self,
        table: &str,
        timing: TriggerTiming,
        event: TriggerEvent,
        row: bool,
    ) -> Result<bool, SQLError>;
    fn hierarchy_scan_tables(
        &self,
        table: &str,
        include_descendants: bool,
    ) -> Result<Vec<String>, SQLError>;
}
/// Enter a stored routine using its bound identity and the caller's security context.
pub trait TriggerRoutineInvoker {
    /// The session that owns both the action statement and its trigger invocations.
    fn routine_session_id(&self) -> crate::routines::transaction::RoutineSessionId;

    fn resolve_bound_trigger_function(
        &self,
        name: &str,
        object_id: Option<[u8; 16]>,
    ) -> Result<uqa_sql::routines::SQLRoutine, SQLError>;
    fn execute_trigger_routine(
        &self,
        function: &uqa_sql::routines::SQLRoutine,
        context: &TriggerRoutineContext,
    ) -> Result<uqa_core::Value, SQLError>;

    /// A value-only provider returns a materialized relation row. Interpreters that retain the originating tuple can also supply its header identity.
    fn execute_trigger_routine_with_tuple(
        &self,
        function: &uqa_sql::routines::SQLRoutine,
        context: &TriggerRoutineContext,
    ) -> Result<crate::routines::TriggerResult, SQLError> {
        let value = self.execute_trigger_routine(function, context)?;
        Ok(crate::routines::TriggerResult::materialized(
            value,
            context.row_descriptor.type_oid,
        ))
    }
}
/// Transaction-owned deferred constraint-trigger queue.
pub trait ConstraintTriggerQueue {
    fn constraint_trigger_is_deferred(&self, trigger: &StoredTrigger) -> Result<bool, SQLError>;
    fn defer_constraint_trigger_event(
        &self,
        event: DeferredConstraintTriggerEvent,
    ) -> Result<(), SQLError>;
}
/// Runs the constraint checks and referential actions that row events carry when a statement's AFTER ROW triggers fire. A referential action queues the events of the rows it writes in `queue`, the queue of the statement whose event fired it.
pub trait RowConstraintCheckRunner {
    fn run_row_constraint_check(
        &self,
        check: &crate::mutation::referential::checks::RowConstraintCheck,
        queue: &super::queue::AfterTriggerQueue,
    ) -> Result<(), SQLError>;
}
#[derive(Clone, Copy)]
pub struct TriggerContext<'a> {
    pub catalog: &'a dyn TriggerCatalog,
    pub tuples: &'a dyn crate::mutation::rows::context::MutationTupleMetadata,
    pub relations: &'a dyn PartitionCatalog,
    pub routines: &'a dyn TriggerRoutineInvoker,
    pub deferrals: &'a dyn ConstraintTriggerQueue,
    pub referrers: &'a dyn ReferentialCatalog,
    pub expressions: &'a dyn RoutineExpressions,
    pub projection: CatalogContext<'a>,
    pub runtime: QueryRuntimeView<'a>,
    pub checks: &'a dyn RowConstraintCheckRunner,
}
