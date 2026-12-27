//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Connect trigger catalog reads, routine entry, and transaction deferral to engine state.
use crate::Engine;
use uqa_execution::{
    mutation::triggers::{
        context::{ConstraintTriggerQueue, TriggerCatalog, TriggerContext, TriggerRoutineInvoker},
        DeferredConstraintTriggerEvent,
    },
    routines::TriggerRoutineContext,
};
use uqa_sql::{
    ast::{ColumnDef, ForeignKey, TriggerEvent, TriggerTiming},
    catalog::events::{ResolvedTrigger, StoredTrigger},
    semantics::referential::ReferentialCatalog,
    SQLError,
};

impl Engine {
    pub(crate) fn trigger_execution_context(&self) -> TriggerContext<'_> {
        TriggerContext {
            catalog: self,
            tuples: self,
            relations: self,
            routines: self,
            deferrals: self,
            referrers: self,
            expressions: self,
            projection: self.catalog_execution(),
            runtime: self.query_runtime_view(),
            checks: self,
        }
    }
}
impl uqa_execution::mutation::triggers::context::RowConstraintCheckRunner for Engine {
    fn run_row_constraint_check(
        &self,
        check: &uqa_execution::mutation::referential::checks::RowConstraintCheck,
        queue: &uqa_execution::mutation::triggers::queue::AfterTriggerQueue,
    ) -> Result<(), SQLError> {
        uqa_execution::mutation::referential::checks::run_row_constraint_check(
            &self.mutation_statement_context().mutation,
            check,
            queue,
        )
    }
}
impl TriggerCatalog for Engine {
    fn insert_declares_transition_table(&self, table: &str) -> Result<bool, SQLError> {
        self.event_lookup_context()
            .insert_declares_transition_table(table)
    }

    fn has_row_triggers(
        &self,
        table: &str,
        event: uqa_sql::ast::TriggerEvent,
    ) -> Result<bool, SQLError> {
        self.event_lookup_context().has_row_triggers(table, event)
    }
    fn trigger_relation_definitions(&self, table: &str) -> Result<Vec<ColumnDef>, SQLError> {
        self.event_analysis_context()
            .trigger_relation_definitions(table)
    }
    fn triggers_for(
        &self,
        table: &str,
        timing: TriggerTiming,
        event: TriggerEvent,
        row: bool,
        updated_columns: &[String],
    ) -> Result<Vec<StoredTrigger>, SQLError> {
        self.event_lookup_context()
            .triggers_for(table, timing, event, row, updated_columns)
    }
    fn resolve_triggers(
        &self,
        table: &str,
        timing: TriggerTiming,
        event: TriggerEvent,
        row: bool,
        updated_columns: Option<&[String]>,
    ) -> Result<Vec<ResolvedTrigger>, SQLError> {
        self.event_lookup_context()
            .resolved_trigger_definitions_for(table, timing, event, row, updated_columns)
    }
    fn trigger_partition_accepts_row(
        &self,
        table: &str,
        row: &uqa_storage::document_store::Document,
    ) -> Result<bool, SQLError> {
        uqa_sql::semantics::partition::partition_constraint_accepts_row(
            &self.partition_context(),
            table,
            row,
            &[],
        )
    }
    fn has_trigger_definition(
        &self,
        table: &str,
        timing: TriggerTiming,
        event: TriggerEvent,
        row: bool,
    ) -> Result<bool, SQLError> {
        self.event_lookup_context()
            .has_trigger_definition(table, timing, event, row)
    }
    fn hierarchy_scan_tables(
        &self,
        table: &str,
        descendants: bool,
    ) -> Result<Vec<String>, SQLError> {
        Engine::hierarchy_scan_tables(self, table, descendants)
    }
}
impl TriggerRoutineInvoker for Engine {
    fn routine_session_id(&self) -> uqa_execution::routines::transaction::RoutineSessionId {
        Engine::routine_session_id(self)
    }

    fn resolve_bound_trigger_function(
        &self,
        name: &str,
        object_id: Option<[u8; 16]>,
    ) -> Result<uqa_sql::routines::SQLRoutine, SQLError> {
        self.event_analysis_context()
            .resolve_bound_trigger_function(name, object_id)
    }
    fn execute_trigger_routine(
        &self,
        function: &uqa_sql::routines::SQLRoutine,
        context: &TriggerRoutineContext,
    ) -> Result<uqa_core::Value, SQLError> {
        Ok(self
            .execute_trigger_routine_with_tuple(function, context)?
            .value)
    }
    fn execute_trigger_routine_with_tuple(
        &self,
        function: &uqa_sql::routines::SQLRoutine,
        context: &TriggerRoutineContext,
    ) -> Result<uqa_execution::routines::TriggerResult, SQLError> {
        crate::capabilities::routine_invocation::execute_trigger_routine_with_tuple(
            self, function, context,
        )
    }
}
impl ConstraintTriggerQueue for Engine {
    fn constraint_trigger_is_deferred(&self, trigger: &StoredTrigger) -> Result<bool, SQLError> {
        Engine::constraint_trigger_is_deferred(self, trigger)
    }
    fn defer_constraint_trigger_event(
        &self,
        event: DeferredConstraintTriggerEvent,
    ) -> Result<(), SQLError> {
        Engine::defer_constraint_trigger_event(self, event)
    }
}
impl ReferentialCatalog for Engine {
    fn session_replication_role_is_replica(&self) -> bool {
        Engine::session_replication_role_is_replica(self)
    }
    fn partition_ancestor_tables(&self, table: &str) -> Result<Vec<String>, SQLError> {
        uqa_sql::semantics::partition::partition_ancestor_tables(self, table)
    }
    fn try_referrers_to(&self, table: &str) -> Result<Vec<(String, ForeignKey)>, String> {
        Engine::referrers_in_execution(self, table).map_err(|error| error.to_string())
    }
}
