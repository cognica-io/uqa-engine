//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind table-function runtime services to retained Engine state and public command boundaries.

use crate::Engine;
use uqa_core::Value;
use uqa_execution::query::table_functions::context::{
    AnalyzerTableFunctions, OperatorJoinBinding, TableFunctionContext, TableFunctionSession,
};
use uqa_execution::scalar::plan::PhysicalSubqueryRunner;
use uqa_operators::OperatorTree;
use uqa_sql::semantics::graph_functions::GraphNameCatalog;
use uqa_sql::{
    ast::OperatorJoinRelations, expr::EngineHook, plan::QueryPlan, SQLError, SQLParam, ScalarExpr,
};
use uqa_storage::FtsIndexStat;

impl GraphNameCatalog for Engine {
    fn list_graphs(&self) -> Result<Vec<String>, SQLError> {
        self.graph_names_in_execution()
            .map_err(|err| SQLError::Internal(format!("read graph catalog: {err}")))
    }
}
impl TableFunctionSession for Engine {
    fn model_scan(
        &self,
        selected: &uqa_sql::catalog::extensions::ModelScanBinding,
        arguments: uqa_core::memory::Produced<Vec<Value>>,
    ) -> Result<uqa_execution::PhysicalProjectRows, SQLError> {
        uqa_execution::catalog::extensions::instances::ModelScanContext {
            registry: self,
            locks: self,
            authority: self,
            session: self,
        }
        .open(self.extension_catalog(), selected, arguments)
    }

    fn extension_catalog(&self) -> uqa_execution::catalog::CatalogReadView {
        self.catalog_execution().catalog_read_view()
    }
    fn statistics_view(&self) -> Option<uqa_execution::cumulative::StatisticsView<'_>> {
        uqa_execution::catalog::services::CatalogSession::statistics(self)
    }
    fn backend_memory_rows(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_execution::PhysicalProjectRows, SQLError> {
        uqa_execution::catalog::backend_memory::stream(self, control)
    }

    fn configuration_rows(
        &self,
        view: uqa_sql::catalog::server_configuration::ConfigurationView,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_execution::PhysicalProjectRows, SQLError> {
        uqa_execution::catalog::projection::configuration::stream(self, view, control)
    }

    fn wal_activity_rows(
        &self,
        operation: uqa_sql::catalog::record_function::CatalogRecord,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_execution::PhysicalProjectRows, SQLError> {
        uqa_execution::catalog::projection::activity::wal::stream(
            &self.catalog_execution(),
            operation,
            control,
        )
    }

    fn replication_slot_rows(
        &self,
        operation: uqa_sql::catalog::record_function::CatalogRecord,
        invocation: Option<&uqa_sql::ast::RoutineInvocationBinding>,
        arguments: &[(Option<String>, Value)],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_execution::PhysicalProjectRows, SQLError> {
        uqa_execution::catalog::replication_slots::stream(
            &self.catalog_execution(),
            operation,
            invocation,
            arguments,
            control,
        )
    }

    fn origin_status_rows(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_execution::PhysicalProjectRows, SQLError> {
        uqa_execution::catalog::projection::origin_status::stream(
            &self.catalog_execution(),
            control,
        )
    }
    fn active_io_rows(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_execution::PhysicalProjectRows, SQLError> {
        uqa_execution::catalog::projection::active_io::stream(&self.catalog_execution(), control)
    }
    fn shared_memory_rows(
        &self,
        view: uqa_sql::catalog::shared_memory::SharedMemoryView,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_execution::PhysicalProjectRows, SQLError> {
        uqa_execution::catalog::projection::shared_memory::stream(
            &self.catalog_execution(),
            view,
            control,
        )
    }
    fn text_search_parser_oid(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<i64, SQLError> {
        uqa_execution::catalog::projection::text_search_parser_oid(
            &self.catalog_execution(),
            name,
            control,
        )
    }
    fn prepared_transaction_rows(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_execution::PhysicalProjectRows, SQLError> {
        uqa_execution::catalog::projection::prepared_transactions::stream(
            &self.catalog_execution(),
            control,
        )
    }
    fn lock_status_rows(&self) -> Result<uqa_execution::PhysicalProjectRows, SQLError> {
        let values =
            uqa_execution::catalog::projection::lock_status_values(&self.catalog_execution())?;
        Ok(uqa_execution::SQLRowStream::new(values.into_iter().map(
            |row| Ok(uqa_execution::PhysicalRow::from_values(Vec::from(row))),
        )))
    }
    fn listening_channels(&self) -> Vec<String> {
        self.listening_channels()
    }
    fn publication_table_rows(
        &self,
        arguments: &[(Option<String>, uqa_core::Value)],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_execution::PhysicalProjectRows, SQLError> {
        uqa_execution::catalog::projection::publication_table_rows(
            &self.catalog_execution(),
            arguments,
            control,
        )
    }
    fn backend_activity_rows(
        &self,
        pid: Option<i32>,
    ) -> Result<uqa_execution::PhysicalProjectRows, SQLError> {
        uqa_execution::catalog::projection::activity::stream(&self.catalog_execution(), pid)
    }
    fn backend_progress_rows(
        &self,
        command: uqa_sql::catalog::backend_progress::ProgressCommand,
    ) -> Result<uqa_execution::PhysicalProjectRows, SQLError> {
        uqa_execution::catalog::projection::progress::stream(&self.catalog_execution(), command)
    }
    fn lookup_multi_xact(
        &self,
        id: std::num::NonZeroU32,
    ) -> Result<uqa_storage::mvcc::MultiXactLookup, SQLError> {
        use uqa_execution::storage_errors::storage_error;
        let control = self.query_retention_control()?;
        self.storage
            .multi_xacts()
            .and_then(|store| store.lookup_multi_xact(id, &control))
            .map_err(|error| storage_error("read tuple MultiXact", &error))
    }
    fn sequence_data(&self, args: &[Value]) -> Result<Value, SQLError> {
        self.sequence_introspection_context()
            .pg_get_sequence_data_value(args)
    }
    fn sequence_parameters(&self, args: &[Value]) -> Result<Value, SQLError> {
        self.sequence_introspection_context()
            .pg_sequence_parameters_value(args)
    }
    fn role_oid(&self, name: &str) -> Result<Option<i64>, SQLError> {
        Ok(
            uqa_execution::catalog::security::roles::RoleCatalogGuards::inquiry_role_definitions(
                self,
            )?
            .get(name)
            .map(|role| role.oid),
        )
    }
}
impl AnalyzerTableFunctions for Engine {
    fn register_named_analyzer(&self, name: &str, config: &str) -> Result<(), String> {
        self.register_named_analyzer(name, config)
    }
    fn drop_named_analyzer(&self, name: &str) -> Result<bool, String> {
        self.drop_named_analyzer(name)
    }
    fn list_named_analyzers(&self) -> Result<Vec<String>, String> {
        self.named_analyzers_in_execution()
    }
    fn set_table_field_analyzer(
        &self,
        table: &str,
        field: &str,
        analyzer: &str,
        phase: &str,
    ) -> Result<(), SQLError> {
        self.with_implicit_transaction(|engine| {
            engine.set_table_field_analyzer_inner(table, field, analyzer, phase)
        })
    }
    fn fts_index_stats(&self, table: Option<&str>) -> Result<Vec<FtsIndexStat>, SQLError> {
        self.fts_index_stats_in_execution(table)
    }
}
impl OperatorJoinBinding for Engine {
    fn lower(
        &self,
        name: &str,
        relations: Option<&OperatorJoinRelations>,
        args: &[ScalarExpr],
        params: &[SQLParam],
    ) -> Result<(OperatorJoinRelations, OperatorTree), SQLError> {
        self.retrieval_binding()
            .lower_join(name, relations, args, params)
    }
}
impl Engine {
    pub(crate) fn table_function_context<'a>(
        &'a self,
        params: &'a [SQLParam],
        eval_hook: &'a dyn EngineHook,
        subquery_runner: &'a dyn PhysicalSubqueryRunner,
        subqueries: &'a [QueryPlan],
    ) -> TableFunctionContext<'a> {
        TableFunctionContext {
            runtime: self.query_runtime_view(),
            session: self,
            analyzers: self,
            graph_names: self,
            cypher: self,
            routines: self.routine_invocation_context(),
            retrieval: self.tree_execution_context(),
            joins: self,
            params,
            eval_hook,
            resolver: self,
            subquery_runner,
            subqueries,
        }
    }
}
