//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Supply current catalog metadata and the configured retrieval planner to statement planning.
use crate::Engine;
use std::sync::Arc;
use uqa_core::catalog_index::CatalogIndexSnapshot;
use uqa_execution::storage_errors::storage_error;
use uqa_planner::{
    statement_planning::{
        rule_inputs::{RuleInputColumns, RuleInputPlanningContext},
        PlannerStatisticsCatalog, RetrievalSourceCosting, StatementStatisticsContext,
        StatisticsTableState,
    },
    ColumnStatistics, LocalAccessEstimate,
};
use uqa_sql::{ast::OperatorJoinRelations, SQLError, ScalarExpr};

impl uqa_sql::plan::ExecutablePlanOptimizer for Engine {
    fn planning_control(&self) -> Result<uqa_core::memory::OwnedProductionControl, SQLError> {
        uqa_sql::plan::ExecutablePlanOptimizer::planning_control(&self.statement_planning_context())
    }
    fn plan_owned_for_execution(
        &self,
        plan: uqa_sql::plan::MutableExecutablePlan,
        params: &[uqa_sql::SQLParam],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_sql::plan::SharedExecutablePlan, SQLError> {
        uqa_sql::plan::ExecutablePlanOptimizer::plan_owned_for_execution(
            &self.statement_planning_context(),
            plan,
            params,
            control,
        )
    }
    fn plan_owned_with_result(
        &self,
        plan: uqa_sql::plan::MutableExecutablePlan,
        params: &[uqa_sql::SQLParam],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<
        (
            uqa_sql::plan::SharedExecutablePlan,
            uqa_sql::binding::statements::AnalyzedResult,
        ),
        SQLError,
    > {
        uqa_sql::plan::ExecutablePlanOptimizer::plan_owned_with_result(
            &self.statement_planning_context(),
            plan,
            params,
            control,
        )
    }
    fn plan_owned_for_statement_cache(
        &self,
        plan: uqa_sql::plan::MutableExecutablePlan,
        params: &[uqa_sql::SQLParam],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(uqa_sql::plan::SharedExecutablePlan, bool), SQLError> {
        uqa_sql::plan::ExecutablePlanOptimizer::plan_owned_for_statement_cache(
            &self.statement_planning_context(),
            plan,
            params,
            control,
        )
    }
    fn plan_owned_with_cached_analysis(
        &self,
        plan: uqa_sql::plan::MutableExecutablePlan,
        params: &[uqa_sql::SQLParam],
        cached: Option<uqa_sql::binding::statements::AnalyzedStatement>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<
        (
            uqa_sql::plan::SharedExecutablePlan,
            Option<uqa_sql::binding::statements::AnalyzedStatement>,
        ),
        SQLError,
    > {
        uqa_sql::plan::ExecutablePlanOptimizer::plan_owned_with_cached_analysis(
            &self.statement_planning_context(),
            plan,
            params,
            cached,
            control,
        )
    }
    fn plan_retained_with_cached_analysis(
        &self,
        plan: uqa_sql::plan::SharedExecutablePlan,
        params: &[uqa_sql::SQLParam],
        cached: Option<uqa_sql::binding::statements::AnalyzedStatement>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<
        (
            uqa_sql::plan::SharedExecutablePlan,
            Option<uqa_sql::binding::statements::AnalyzedStatement>,
        ),
        SQLError,
    > {
        uqa_sql::plan::ExecutablePlanOptimizer::plan_retained_with_cached_analysis(
            &self.statement_planning_context(),
            plan,
            params,
            cached,
            control,
        )
    }
    fn plan_with_cached_analysis(
        &self,
        plan: uqa_sql::plan::UnifiedPlan,
        params: &[uqa_sql::SQLParam],
        cached: Option<uqa_sql::binding::statements::AnalyzedStatement>,
    ) -> Result<
        (
            uqa_sql::plan::SharedExecutablePlan,
            Option<uqa_sql::binding::statements::AnalyzedStatement>,
        ),
        SQLError,
    > {
        uqa_sql::plan::ExecutablePlanOptimizer::plan_with_cached_analysis(
            &self.statement_planning_context(),
            plan,
            params,
            cached,
        )
    }

    fn plan_for_statement_cache(
        &self,
        plan: uqa_sql::plan::UnifiedPlan,
        params: &[uqa_sql::SQLParam],
    ) -> Result<(uqa_sql::plan::SharedExecutablePlan, bool), SQLError> {
        uqa_sql::plan::ExecutablePlanOptimizer::plan_for_statement_cache(
            &self.statement_planning_context(),
            plan,
            params,
        )
    }

    fn plan_for_execution(
        &self,
        plan: uqa_sql::plan::UnifiedPlan,
        params: &[uqa_sql::SQLParam],
    ) -> Result<uqa_sql::plan::SharedExecutablePlan, SQLError> {
        uqa_sql::plan::ExecutablePlanOptimizer::plan_for_execution(
            &self.statement_planning_context(),
            plan,
            params,
        )
    }

    fn plan_with_result(
        &self,
        plan: uqa_sql::plan::UnifiedPlan,
        params: &[uqa_sql::SQLParam],
    ) -> Result<
        (
            uqa_sql::plan::SharedExecutablePlan,
            uqa_sql::binding::statements::AnalyzedResult,
        ),
        SQLError,
    > {
        uqa_sql::plan::ExecutablePlanOptimizer::plan_with_result(
            &self.statement_planning_context(),
            plan,
            params,
        )
    }
}

impl Engine {
    pub(crate) fn statement_statistics_context(&self) -> StatementStatisticsContext<'_> {
        StatementStatisticsContext {
            catalog: self,
            volatility: self,
            retrieval: self,
        }
    }
    pub(crate) fn rule_input_planning_context(&self) -> RuleInputPlanningContext<'_> {
        RuleInputPlanningContext {
            rules: self,
            views: self.view_rewrite_context(),
            columns: self,
            volatility: self,
        }
    }
}
fn heap_sample(
    state: &uqa_storage::statistics_maintenance::StatisticsMaintenance,
) -> Option<uqa_planner::cardinality::HeapSample> {
    Some(uqa_planner::cardinality::HeapSample {
        rows: state.relation_rows()?,
        pages: state.relation_pages()?,
        visible: state.visible_pages(),
    })
}

impl StatisticsTableState for crate::TableState {}

impl PlannerStatisticsCatalog for Engine {
    fn cost_routines(&self) -> Option<&dyn uqa_sql::routines::RoutineResolution> {
        Some(self)
    }

    fn visit_model_source(
        &self,
        target: uqa_sql::catalog::extensions::BoundModelScan,
        visit: &mut uqa_sql::catalog::extensions::models::ModelSourceVisitor<'_>,
    ) -> Result<(), uqa_sql::SQLError> {
        self.catalog_execution()
            .catalog_read_view()
            .visit_model_source(target, visit)
    }

    fn index_covers_scan(
        &self,
        block: &uqa_sql::plan::QueryBlockPlan,
        field: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, uqa_sql::SQLError> {
        let Some(source) = block.from.as_ref() else {
            return Ok(false);
        };
        let scope = super::query_scope::new_for_statement_with_control(self, None, control)?;
        let Some(projections) =
            super::query_planning::column_prune_for_stmt(self, block, source, &scope, None)?
        else {
            return Ok(false);
        };
        uqa_execution::query::block::index_covers_scan(
            self,
            block,
            field,
            &projections,
            &scope,
            control,
        )
    }
    fn placed_filters(
        &self,
        block: &uqa_sql::plan::QueryBlockPlan,
        source: &uqa_sql::plan::SourcePlan,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_planner::filter_pushdown::FilterPlacement>, SQLError> {
        let scope = super::query_scope::new_for_statement_with_control(self, None, control)?;
        let Some(local) =
            super::query_planning::qualifier_filters_for_stmt(self, block, source, &scope)?
        else {
            return Ok(None);
        };
        let residual = super::query_planning::final_filter_after_qualifier_pushdown(
            self,
            block,
            source,
            Some(&local),
            &scope,
        )?;
        Ok(Some(uqa_planner::filter_pushdown::FilterPlacement {
            local,
            residual,
        }))
    }
    fn subquery_key_domain(
        &self,
        query: &uqa_sql::plan::QueryPlan,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_sql::catalog::index::lookup::EqualityDomain>, SQLError> {
        let scope = super::query_scope::new_for_statement_with_control(self, None, control)?;
        match uqa_execution::query::binding::subquery_key_domain(self, query, &[], &scope, control)
        {
            Ok(domain) => Ok(domain),
            Err(error) if matches!(error.sqlstate(), Some("53200" | "57014")) => Err(error),
            Err(_) => Ok(None),
        }
    }
    fn lookup_column(
        &self,
        table: &str,
        field: &str,
    ) -> Result<Option<uqa_sql::catalog::index::lookup::LookupColumn>, SQLError> {
        use uqa_sql::catalog::index::lookup::{is_unique_column, EqualityDomain, LookupColumn};
        let Some(name) = self.resolved_table_name(table)? else {
            return Ok(None);
        };
        let Some(state) = self
            .try_table(&name)
            .map_err(|err| storage_error("read index key metadata", &err))?
        else {
            return Ok(None);
        };
        let columns = state.columns.snapshot();
        let Some((position, column)) = columns
            .iter()
            .enumerate()
            .find(|(_, column)| column.name == field)
        else {
            return Ok(None);
        };
        let Some(domain) = EqualityDomain::of(&column.ty, column.collation_oid) else {
            return Ok(None);
        };
        let position = u16::try_from(position).map_err(|_| {
            SQLError::Internal("index column exceeds the table attribute range".into())
        })?;
        let unique = self.query_hierarchy_scan_tables(&name, true)?.len() == 1
            && is_unique_column(
                &name,
                column,
                &columns,
                &state.key_constraints.snapshot(),
                PlannerStatisticsCatalog::catalog_indexes(self)?.iter(),
            )?;
        Ok(Some(LookupColumn {
            position,
            domain,
            unique,
        }))
    }
    fn storage_table(
        &self,
        table: &str,
    ) -> Result<Option<Arc<dyn StatisticsTableState>>, SQLError> {
        self.try_table(table)
            .map(|state| state.map(|state| state as Arc<dyn StatisticsTableState>))
            .map_err(|error| {
                storage_error(
                    &format!("resolve optimizer storage table `{table}`"),
                    &error,
                )
            })
    }
    fn hierarchy_scan_tables(&self, table: &str) -> Result<Vec<String>, SQLError> {
        self.query_hierarchy_scan_tables(table, true)
    }
    fn measured_relation_rows(&self, table: &str) -> Result<Option<u64>, SQLError> {
        Ok(self
            .measured_relation_size(table)?
            .and_then(|size| size.relation_rows()))
    }
    fn heap_columns(
        &self,
        table: &str,
    ) -> Result<Option<uqa_planner::cardinality::HeapColumns>, SQLError> {
        self.scan_statistics_for(table, None)
    }
    fn scan_columns(
        &self,
        table: &str,
        field: &str,
    ) -> Result<Option<uqa_planner::cardinality::HeapColumns>, SQLError> {
        self.scan_statistics_for(table, Some(field))
    }
    fn table_row_count(&self, table: &str) -> Result<u64, SQLError> {
        self.table_row_estimate(table)
    }
    fn column_statistics(&self, table: &str) -> Result<ColumnStatistics, SQLError> {
        self.try_query_column_stats(table).map_err(|error| {
            storage_error(&format!("read optimizer statistics for `{table}`"), &error)
        })
    }
    fn resolved_table_name(&self, table: &str) -> Result<Option<String>, SQLError> {
        self.resolve_table_name(table)
            .map_err(|error| storage_error("resolve optimizer index target", &error))
    }
    fn catalog_indexes(&self) -> Result<CatalogIndexSnapshot, SQLError> {
        self.catalog_index_snapshot_in_execution()
            .map_err(|error| storage_error("read optimizer catalog indexes", &error))
    }
}
impl Engine {
    fn scan_statistics_for(
        &self,
        table: &str,
        field: Option<&str>,
    ) -> Result<Option<uqa_planner::cardinality::HeapColumns>, SQLError> {
        let Some(crate::statistics::SampledTable {
            name,
            state,
            mut population,
        }) = self.sampled_table(table)?
        else {
            return Ok(None);
        };
        let statistics = state.column_stats.read().clone();
        let columns = state.columns.snapshot();
        let index =
            if let Some(field) = field.filter(|_| statistics.index_statistics().next().is_some()) {
                self.add_pending_heap_writes(state.object_id(), &mut population)
                    .map_err(|error| storage_error("read uncommitted heap widths", &error))?;
                self.physical_index_definitions()
                    .map_err(|error| storage_error("read selected index statistics", &error))?
                    .field_scan_index(
                        &name,
                        state.object_id(),
                        &columns,
                        &uqa_storage::ValueIndexKey::Column(field.to_owned()),
                    )
                    .and_then(|owner| {
                        let (key, fill) = owner.heap_key(&columns)?;
                        let sample = statistics.index_statistics_for(&owner.identity())?.btree?;
                        let writes = population.heap_writes();
                        let average_width = key
                            .attribute_number
                            .and_then(|n| population.attribute_bytes().average(n, writes));
                        Some(uqa_planner::cardinality::ScanIndex {
                            sample,
                            fill,
                            writes,
                            average_width,
                        })
                    })
            } else {
                None
            };
        Ok(Some(uqa_planner::cardinality::HeapColumns {
            columns,
            statistics,
            index,
            measured: heap_sample(&population),
        }))
    }
}

impl RetrievalSourceCosting for Engine {
    fn operator_join_access(
        &self,
        name: &str,
        relations: Option<&OperatorJoinRelations>,
        args: &[ScalarExpr],
    ) -> Result<LocalAccessEstimate, SQLError> {
        crate::operator_tree_bridge::estimate_operator_join_table_function(
            self,
            name,
            relations,
            args,
            &[],
        )
    }
    fn local_access(
        &self,
        table: &str,
        predicate: &ScalarExpr,
    ) -> Result<Option<LocalAccessEstimate>, SQLError> {
        crate::operator_tree_bridge::estimate_local_access(self, table, predicate, &[])
    }
}
impl RuleInputColumns for Engine {
    fn source_column_names(
        &self,
        table: &str,
        relations_bound: bool,
    ) -> Result<Option<Vec<String>>, SQLError> {
        uqa_execution::catalog::projection::query_source_column_names(
            &self.catalog_execution(),
            table,
            relations_bound,
        )
    }
}

impl Engine {
    pub(crate) fn statement_planning_context(
        &self,
    ) -> uqa_planner::statement_planning::executable::StatementPlanningContext<'_> {
        uqa_planner::statement_planning::executable::StatementPlanningContext {
            analysis: uqa_sql::binding::statements::StatementAnalysisContext {
                scopes: self,
                routines: self,
                aliases: self,
            },
            aggregates: self,
            optimization: self,
            constant_evaluator: uqa_execution::scalar::eval_constant_scalar_with_control,
        }
    }
}
impl uqa_planner::statement_planning::executable::StatementOptimizationContexts for Engine {
    fn production_resources(
        &self,
    ) -> Result<Option<uqa_planner::statement_planning::executable::PlanningResources>, SQLError>
    {
        let control = self.query_retention_control()?;
        Ok(Some(
            uqa_planner::statement_planning::executable::PlanningResources::new(
                control.memory().clone(),
                control.cancellation().clone(),
            ),
        ))
    }
    fn constant_storage(
        &self,
    ) -> Result<Option<Arc<dyn uqa_sql::ir::ConstantValueStorage>>, SQLError> {
        let bytes =
            uqa_execution::query::runtime::QueryMemorySettings::work_mem_bytes(&*self.session)?;
        Ok(Some(Arc::new(
            uqa_execution::scalar::RetainedConstants::new(bytes),
        )))
    }
    fn constant_storage_with_control(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<Arc<dyn uqa_sql::ir::ConstantValueStorage>>, SQLError> {
        let bytes =
            uqa_execution::query::runtime::QueryMemorySettings::work_mem_bytes(&*self.session)?;
        uqa_execution::scalar::RetainedConstants::shared_with_control(bytes, control).map(Some)
    }
    fn builtin_permissions(
        &self,
    ) -> Option<Arc<dyn uqa_sql::catalog::security::builtin_routines::BuiltinRoutineExecution>>
    {
        Some(Arc::new(uqa_execution::catalog::security::builtin_routines::execution::BuiltinRoutinePermissions::capture(&self.catalog_execution())))
    }
    fn statistics(&self) -> StatementStatisticsContext<'_> {
        self.statement_statistics_context()
    }

    fn builtin_permissions_with_control(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<
        Option<Arc<dyn uqa_sql::catalog::security::builtin_routines::BuiltinRoutineExecution>>,
        SQLError,
    > {
        uqa_execution::catalog::security::builtin_routines::execution::BuiltinRoutinePermissions::shared_with_control(&self.catalog_execution(), control).map(Some)
    }
    fn rule_inputs(&self) -> RuleInputPlanningContext<'_> {
        self.rule_input_planning_context()
    }
    fn routine_inlining(&self) -> Option<uqa_sql::routines::inlining::RoutineInliningContext<'_>> {
        let compilation = self.routine_definition_context().compilation.analysis;
        Some(uqa_sql::routines::inlining::RoutineInliningContext {
            routines: compilation.routines,
            types: compilation.types,
            parsers: compilation.parsers,
            catalog: compilation.catalog,
            relations: compilation.relations,
            authority: self,
            volatility: self,
            expressions: self,
        })
    }
}

#[cfg(test)]
pub(crate) fn estimate_engine_plan(
    engine: &Engine,
    plan: &uqa_sql::plan::UnifiedPlan,
) -> Result<uqa_planner::plan_cost::PlanCost, SQLError> {
    uqa_planner::statement_planning::executable::estimate_plan(
        &engine.statement_planning_context(),
        plan,
    )
}

pub(crate) fn optimize_engine_query(
    engine: &Engine,
    query: std::borrow::Cow<'_, uqa_planner::QueryPlan>,
) -> Result<uqa_sql::plan::OwnedQueryPlan, SQLError> {
    uqa_planner::statement_planning::executable::optimize_query(
        &engine.statement_planning_context(),
        query,
    )
}

#[cfg(test)]
pub(crate) fn optimize_engine_plan(
    engine: &Engine,
    plan: uqa_planner::UnifiedPlan,
) -> Result<uqa_sql::plan::OwnedExecutablePlan, SQLError> {
    uqa_planner::statement_planning::executable::optimize_plan(
        &engine.statement_planning_context(),
        plan,
    )
}

impl uqa_sql::routines::inlining::RoutinePlanExpressions for Engine {
    fn evaluate_constant_routine_with_control(
        &self,
        expression: &ScalarExpr,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<uqa_core::Value>, SQLError> {
        let scope =
            crate::capabilities::query_scope::new_for_current_routine_with_control(self, control)?;
        let hook = crate::capabilities::query_expressions::ScopedEngineHook::new(self, &scope);
        uqa_execution::query::catalog_expression::evaluate_catalog_scalar_with_control(
            expression.copy_for_rewrite(control)?,
            &uqa_sql::ResultRow::new(),
            &uqa_sql::RowSchema::default(),
            &[],
            &hook,
            control,
            Ok,
        )
    }

    fn evaluate_constant_routine(
        &self,
        expression: &ScalarExpr,
    ) -> Result<uqa_core::Value, SQLError> {
        uqa_execution::query::catalog_expression::eval_scalar_plan_with_schema(
            self,
            crate::capabilities::query_scope::new_for_current_routine(self)?,
            expression,
            &uqa_sql::ResultRow::new(),
            &uqa_sql::RowSchema::default(),
            &[],
        )
    }
}
