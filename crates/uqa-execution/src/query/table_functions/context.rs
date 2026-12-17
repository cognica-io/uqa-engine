//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Compose table-function evaluation from live runtime, catalog, routine, and retrieval services.

use crate::operator_tree::runtime::TreeExecutionContext;
use crate::query::{cypher::CypherTableRuntime, runtime::QueryRuntimeView};
use crate::routines::invocation::context::RoutineInvocationContext;
use crate::scalar::plan::PhysicalSubqueryRunner;
use uqa_core::Value;
use uqa_operators::OperatorTree;
use uqa_sql::{
    ast::OperatorJoinRelations, expr::EngineHook, plan::QueryPlan,
    semantics::graph_functions::GraphNameCatalog, SQLError, SQLParam, ScalarExpr,
};
use uqa_storage::FtsIndexStat;

pub trait TableFunctionSession {
    fn model_scan(
        &self,
        selected: &uqa_sql::catalog::extensions::ModelScanBinding,
        arguments: uqa_core::memory::Produced<Vec<Value>>,
    ) -> Result<crate::PhysicalProjectRows, SQLError>;

    fn extension_catalog(&self) -> crate::catalog::CatalogReadView;
    fn statistics_view(&self) -> Option<crate::cumulative::StatisticsView<'_>>;
    fn backend_memory_rows(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<crate::PhysicalProjectRows, SQLError>;
    fn configuration_rows(
        &self,
        view: uqa_sql::catalog::server_configuration::ConfigurationView,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<crate::PhysicalProjectRows, SQLError>;
    fn wal_activity_rows(
        &self,
        operation: uqa_sql::catalog::record_function::CatalogRecord,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<crate::PhysicalProjectRows, SQLError>;

    fn replication_slot_rows(
        &self,
        operation: uqa_sql::catalog::record_function::CatalogRecord,
        invocation: Option<&uqa_sql::ast::RoutineInvocationBinding>,
        arguments: &[(Option<String>, Value)],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<crate::PhysicalProjectRows, SQLError>;

    fn origin_status_rows(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<crate::PhysicalProjectRows, SQLError>;
    fn active_io_rows(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<crate::PhysicalProjectRows, SQLError>;
    fn shared_memory_rows(
        &self,
        view: uqa_sql::catalog::shared_memory::SharedMemoryView,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<crate::PhysicalProjectRows, SQLError>;
    fn listening_channels(&self) -> Vec<String>;
    fn prepared_transaction_rows(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<crate::PhysicalProjectRows, SQLError>;
    fn lock_status_rows(&self) -> Result<crate::PhysicalProjectRows, SQLError>;
    fn publication_table_rows(
        &self,
        arguments: &[(Option<String>, Value)],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<crate::PhysicalProjectRows, SQLError>;
    fn backend_activity_rows(
        &self,
        pid: Option<i32>,
    ) -> Result<crate::PhysicalProjectRows, SQLError>;
    fn backend_progress_rows(
        &self,
        command: uqa_sql::catalog::backend_progress::ProgressCommand,
    ) -> Result<crate::PhysicalProjectRows, SQLError>;
    fn lookup_multi_xact(
        &self,
        id: std::num::NonZeroU32,
    ) -> Result<uqa_storage::mvcc::MultiXactLookup, SQLError>;
    fn sequence_data(&self, args: &[Value]) -> Result<Value, SQLError>;
    fn sequence_parameters(&self, args: &[Value]) -> Result<Value, SQLError>;
    /// The OID of the role with this name in the statement's catalog.
    fn role_oid(&self, name: &str) -> Result<Option<i64>, SQLError>;
    fn text_search_parser_oid(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<i64, SQLError>;
}

pub trait AnalyzerTableFunctions: crate::query::scalar_projection::AnalyzerRevisions {
    fn register_named_analyzer(&self, name: &str, config: &str) -> Result<(), String>;
    fn drop_named_analyzer(&self, name: &str) -> Result<bool, String>;
    fn list_named_analyzers(&self) -> Result<Vec<String>, String>;
    fn set_table_field_analyzer(
        &self,
        table: &str,
        field: &str,
        analyzer: &str,
        phase: &str,
    ) -> Result<(), SQLError>;
    fn fts_index_stats(&self, table: Option<&str>) -> Result<Vec<FtsIndexStat>, SQLError>;
}

/// Bind both relation operands before execution schedules their independent physical plans.
pub trait OperatorJoinBinding {
    fn lower(
        &self,
        name: &str,
        relations: Option<&OperatorJoinRelations>,
        args: &[ScalarExpr],
        params: &[SQLParam],
    ) -> Result<(OperatorJoinRelations, OperatorTree), SQLError>;
}

pub struct TableFunctionContext<'a> {
    pub runtime: QueryRuntimeView<'a>,
    pub session: &'a dyn TableFunctionSession,
    pub analyzers: &'a dyn AnalyzerTableFunctions,
    pub graph_names: &'a dyn GraphNameCatalog,
    pub cypher: &'a dyn CypherTableRuntime,
    pub routines: RoutineInvocationContext<'a>,
    pub retrieval: TreeExecutionContext<'a>,
    pub joins: &'a dyn OperatorJoinBinding,
    pub params: &'a [SQLParam],
    pub eval_hook: &'a dyn EngineHook,
    /// Catalog types and routines for binding argument expressions before evaluation.
    pub resolver: &'a dyn uqa_sql::FunctionTypeResolver,
    pub subquery_runner: &'a dyn PhysicalSubqueryRunner,
    pub subqueries: &'a [QueryPlan],
}
