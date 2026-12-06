//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Assemble independent capabilities for physical FROM execution.

use crate::{session::StatementReadSnapshot, Engine};
use uqa_execution::query::sources::context::{ForeignSourceRows, ForeignTableScan};
use uqa_execution::query::{
    sources::context::{SourceContext, SourcePlanning},
    CTEScope,
};
use uqa_sql::{
    plan::{
        source_projection::{ColumnPrune, QualifierFilters},
        QueryBlockPlan, SourcePlan,
    },
    SQLError, ScalarExpr,
};

impl Engine {
    pub(crate) fn source_execution_context(&self) -> SourceContext<'_, StatementReadSnapshot> {
        SourceContext {
            relational: self.relational_context(),
            ctes: self.cte_execution_context(),
            scans: self.table_scan_context(),
            retrieval: self.table_retrieval_context(),
            locking: self.row_lock_context(),
            catalog: self.catalog_execution(),
            planning: self,
            foreign_tables: Some(self),
            volatility: self,
            types: self,
            text_indexes: self,
            documents: self,
            relation_retrieval: self,
        }
    }
}

impl SourcePlanning<StatementReadSnapshot> for Engine {
    fn constructs_whole_row(
        &self,
        source: &SourcePlan,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        uqa_planner::empty_sources::constructs_whole_row(source, self, self, control)
    }
    fn source_is_empty(&self, source: &SourcePlan) -> bool {
        uqa_planner::empty_sources::source_is_empty(source)
    }
    fn block_input_is_empty(&self, statement: &QueryBlockPlan) -> bool {
        uqa_planner::empty_sources::block_input_is_empty(statement)
    }
    fn prefer_nested_loop(
        &self,
        kind: uqa_sql::ast::JoinKind,
        left: &SourcePlan,
        right: &SourcePlan,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        uqa_planner::statement_planning::prefer_nested_loop(self, kind, left, right, control)
    }
    fn work_table_projection(
        &self,
        block: &QueryBlockPlan,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        uqa_planner::empty_sources::work_table_projection(block, name, self, self, control)
    }
    fn join_input_is_empty(&self, join: &SourcePlan, right: bool) -> bool {
        uqa_planner::empty_sources::join_input_is_empty(join, right)
    }
    fn column_prune_with_filter(
        &self,
        statement: &QueryBlockPlan,
        source: &SourcePlan,
        filter: Option<&ScalarExpr>,
        scope: &CTEScope<StatementReadSnapshot>,
        schema: Option<&uqa_sql::RowSchema>,
    ) -> Result<Option<ColumnPrune>, SQLError> {
        super::query_planning::column_prune_for_stmt_with_filter(
            self, statement, source, filter, scope, schema,
        )
    }
    fn column_prune(
        &self,
        statement: &QueryBlockPlan,
        source: &SourcePlan,
        scope: &CTEScope<StatementReadSnapshot>,
        schema: Option<&uqa_sql::RowSchema>,
    ) -> Result<Option<ColumnPrune>, SQLError> {
        super::query_planning::column_prune_for_stmt(self, statement, source, scope, schema)
    }
    fn qualifier_filters(
        &self,
        statement: &QueryBlockPlan,
        source: &SourcePlan,
        scope: &CTEScope<StatementReadSnapshot>,
    ) -> Result<Option<QualifierFilters>, SQLError> {
        super::query_planning::qualifier_filters_for_stmt(self, statement, source, scope)
    }
    fn residual_filter(
        &self,
        statement: &QueryBlockPlan,
        source: &SourcePlan,
        filters: Option<&QualifierFilters>,
        scope: &CTEScope<StatementReadSnapshot>,
    ) -> Result<Option<uqa_sql::plan::OwnedScalarExpr>, SQLError> {
        super::query_planning::final_filter_after_qualifier_pushdown(
            self, statement, source, filters, scope,
        )
    }
    fn propagated_join_filters(
        &self,
        filters: &QualifierFilters,
        source: &SourcePlan,
        target: &SourcePlan,
        on: Option<&ScalarExpr>,
    ) -> Result<Option<QualifierFilters>, SQLError> {
        let resources =
            uqa_execution::query::relational::QueryExpressionFactory::production_resources(self)?;
        uqa_planner::source_filters::propagated_join_filters_with_control(
            filters,
            source,
            target,
            on,
            &resources.control(),
        )
    }
}

impl ForeignTableScan for Engine {
    fn scan_foreign_source(
        &self,
        name: &str,
        filter: Option<&ScalarExpr>,
        params: &[uqa_sql::SQLParam],
    ) -> Result<ForeignSourceRows<'_>, String> {
        let predicates =
            uqa_execution::query::block::foreign::fdw_predicates_from_where(filter, params);
        self.scan_foreign_table_stream(name, None, &predicates, None)
    }
}
