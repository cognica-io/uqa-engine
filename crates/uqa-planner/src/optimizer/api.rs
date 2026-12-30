//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Optimizer configuration, statistics seam, and public entry points.

use super::{
    AggregateClassifier, JoinGraphError, RelationStats, ScalarExpr, SourcePlan, UnifiedPlan,
};
use crate::LocalAccessEstimate;

/// Errors raised while simplifying expressions or choosing a physical join order.
#[derive(Debug, thiserror::Error)]
pub enum OptimizerError {
    #[error(transparent)]
    Expression(#[from] uqa_sql::SQLError),
    #[error(transparent)]
    JoinGraph(#[from] JoinGraphError),
}

impl OptimizerError {
    pub(crate) fn into_sql(self) -> uqa_sql::SQLError {
        match self {
            Self::Expression(error) => error,
            Self::JoinGraph(error) => {
                uqa_sql::SQLError::Internal(format!("optimize SQL join order: {error}"))
            }
        }
    }
}

pub type OptimizerResult<T> = Result<T, OptimizerError>;

impl From<crate::JoinOrderError> for OptimizerError {
    fn from(error: crate::JoinOrderError) -> Self {
        match error {
            crate::JoinOrderError::Graph(error) => Self::JoinGraph(error),
            crate::JoinOrderError::Production(error) => Self::Expression(error.into()),
        }
    }
}

/// Evaluate a planner-proven constant under the optimizer's production allowance, retaining the result's constructor lease.
pub type ConstantEvaluator =
    fn(
        &ScalarExpr,
        &[uqa_sql::SQLParam],
        &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<uqa_core::Value>, uqa_sql::SQLError>;

/// Plan an already analyzed scalar at its owning command's preparation boundary. This uses the same lazy conditional simplification and constant-error propagation as query planning.
pub fn optimize_scalar_expression(
    expression: &mut ScalarExpr,
    config: &OptimizerConfig,
) -> Result<(), uqa_sql::SQLError> {
    super::optimize_scalar_slot(expression, config)
}

/// Simplify an independently owned scalar under its existing statement allowance.
pub fn optimize_owned_scalar_expression(
    expression: uqa_sql::plan::OwnedScalarExpr,
    config: &OptimizerConfig<'_>,
) -> Result<uqa_sql::plan::OwnedScalarExpr, uqa_sql::SQLError> {
    super::scalar::owned::optimize(expression, config)
}

type ConstantStorageResult =
    Result<Option<std::sync::Arc<dyn uqa_sql::ir::ConstantValueStorage>>, uqa_sql::SQLError>;

/// Borrowed initialization is used only while optimizing a VALUES command; produced literals own their storage independently.
#[derive(Clone, Copy)]
pub(crate) struct ConstantStorageFactory<'a>(
    pub &'a dyn Fn(&uqa_core::memory::ProductionControl<'_>) -> ConstantStorageResult,
);

impl std::fmt::Debug for ConstantStorageFactory<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConstantStorageFactory")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub struct OptimizerConfig<'a> {
    /// Allocation owner and cancellation scopes for optimizer producers.
    pub production: uqa_core::memory::ProductionControl<'a>,
    /// CASE/COALESCE result types and arm coercions have already been retained by the caller. Unreachable arms can be discarded without changing subsequent type inference.
    pub coerced_conditionals: bool,
    pub enable_filter_pushdown: bool,
    pub enable_boolean_simplify: bool,
    pub enable_vector_threshold_merge: bool,
    pub enable_join_reordering: bool,
    /// Shared scalar execution supplied by the engine composition boundary.
    pub constant_evaluator: ConstantEvaluator,
    /// Shared storage for immutable builtin constants produced while optimizing VALUES inputs.
    pub constant_storage: Option<std::sync::Arc<dyn uqa_sql::ir::ConstantValueStorage>>,
    pub(super) retain_values_constants: bool,
    pub(crate) constant_storage_factory: Option<ConstantStorageFactory<'a>>,
    /// Retained selected-call authority for immutable evaluation. An absent catalog has no mutable routine ACLs.
    pub builtin_permissions: Option<
        std::sync::Arc<dyn uqa_sql::catalog::security::builtin_routines::BuiltinRoutineExecution>,
    >,
    /// Selected SQL functions expanded in the caller's plan, never in stored syntax.
    pub routine_inlining: Option<uqa_sql::routines::inlining::RoutineInliningContext<'a>>,
    pub(super) active_inline_routines: &'a [[u8; 16]],
}

impl OptimizerConfig<'_> {
    /// Borrow the current call stack while extending it under the statement's allowance for a nested inline expansion.
    pub(super) fn with_inline_routine<T>(
        &self,
        identity: [u8; 16],
        optimize: impl FnOnce(&OptimizerConfig<'_>) -> Result<T, uqa_sql::SQLError>,
    ) -> Result<T, uqa_sql::SQLError> {
        let mut active = uqa_core::memory::ProductionVec::new(self.production);
        active.reserve(self.active_inline_routines.len() + 1)?;
        active.extend_from_slice(self.active_inline_routines)?;
        active.push_copy(identity)?;
        let active = active.finish()?;
        let nested = OptimizerConfig {
            active_inline_routines: &active,
            ..self.clone()
        };
        optimize(&nested)
    }

    pub(super) fn for_values(
        &self,
        rows: &[Vec<ScalarExpr>],
    ) -> Result<Option<Self>, uqa_sql::SQLError> {
        if rows.iter().all(Vec::is_empty) {
            return Ok(None);
        }
        let mut config = self.clone();
        config.retain_values_constants = true;
        if config.constant_storage.is_none() {
            if let Some(factory) = config.constant_storage_factory {
                config.constant_storage = factory.0(&config.production)?;
            }
        }
        Ok(Some(config))
    }

    #[must_use]
    pub const fn new(constant_evaluator: ConstantEvaluator) -> Self {
        Self {
            production: uqa_core::memory::ProductionControl::uncontrolled(),
            coerced_conditionals: false,
            enable_filter_pushdown: true,
            enable_boolean_simplify: true,
            enable_vector_threshold_merge: true,
            enable_join_reordering: true,
            constant_evaluator,
            constant_storage: None,
            retain_values_constants: false,
            constant_storage_factory: None,
            builtin_permissions: None,
            routine_inlining: None,
            active_inline_routines: &[],
        }
    }
}

/// Cardinality and column statistics used to cost base relations during
/// join enumeration. Engines implement this against their live catalogue;
/// callers without a catalogue still get deterministic DPccp enumeration
/// from the optimizer's fallback cardinality.
pub trait SourceStatistics {
    fn cost_routines(&self) -> Option<&dyn uqa_sql::routines::RoutineResolution> {
        None
    }

    fn visit_model_source(
        &self,
        _target: uqa_sql::catalog::extensions::BoundModelScan,
        _visit: &mut uqa_sql::catalog::extensions::models::ModelSourceVisitor<'_>,
    ) -> Result<(), uqa_sql::SQLError> {
        Ok(())
    }

    fn relation_statistics(&self, table: &str) -> Option<RelationStats>;

    /// Estimate a relation's population without collecting per-column distributions.
    fn relation_row_count(&self, table: &str) -> Option<u64> {
        self.relation_statistics(table).map(|stats| stats.row_count)
    }

    /// The physical declaration fixes attribute order, even before a column sample is available.
    fn heap_columns(
        &self,
        _table: &str,
    ) -> Result<Option<crate::cardinality::HeapColumns>, uqa_sql::SQLError> {
        Ok(None)
    }

    /// Read the table and the index selected for a column from one relation generation.
    fn scan_columns(
        &self,
        table: &str,
        _field: &str,
    ) -> Result<Option<crate::cardinality::HeapColumns>, uqa_sql::SQLError> {
        self.heap_columns(table)
    }

    /// A physical heap, if the source resolves to one in the current scope.
    fn heap_estimate(
        &self,
        table: &str,
        current: u64,
        field: &str,
    ) -> Result<Option<crate::cardinality::HeapEstimate>, uqa_sql::SQLError> {
        self.scan_columns(table, field)?
            .map(|heap| heap.estimate(current, Some(field)))
            .transpose()
    }

    /// Equality semantics and full unique-key access for a physical table attribute.
    fn lookup_column(
        &self,
        _table: &str,
        _field: &str,
    ) -> Option<uqa_sql::catalog::index::lookup::LookupColumn> {
        None
    }
    /// Can the selected field index supply every demanded column of this range?
    fn index_covers_scan(
        &self,
        _block: &uqa_sql::plan::QueryBlockPlan,
        _field: &str,
        _control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, uqa_sql::SQLError> {
        Ok(false)
    }
    fn placed_filters(
        &self,
        _block: &uqa_sql::plan::QueryBlockPlan,
        _source: &SourcePlan,
        _control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<crate::filter_pushdown::FilterPlacement>, uqa_sql::SQLError> {
        Ok(None)
    }
    fn subquery_key_domain(
        &self,
        _query: &uqa_sql::plan::QueryPlan,
        _control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_sql::catalog::index::lookup::EqualityDomain>, uqa_sql::SQLError> {
        Ok(None)
    }

    /// Estimate a non-table source that can participate as one atom in an
    /// inner-join region. Returning `None` keeps that region in SQL order.
    fn source_access_estimate(&self, _source: &SourcePlan) -> Option<LocalAccessEstimate> {
        None
    }

    /// Estimate a predicate that references only `table`. Returning `None`
    /// delegates to the planner's scalar selectivity model.
    fn local_access_estimate(
        &self,
        _table: &str,
        _predicate: &ScalarExpr,
    ) -> Option<LocalAccessEstimate> {
        None
    }
}

impl<F> SourceStatistics for F
where
    F: Fn(&str) -> Option<RelationStats>,
{
    fn relation_statistics(&self, table: &str) -> Option<RelationStats> {
        self(table)
    }
}

struct NoSourceStatistics;

impl SourceStatistics for NoSourceStatistics {
    fn relation_statistics(&self, _table: &str) -> Option<RelationStats> {
        None
    }
}

pub(super) struct NoRegisteredAggregates;

impl AggregateClassifier for NoRegisteredAggregates {
    fn is_registered_aggregate(&self, _name: &str) -> bool {
        false
    }
}

/// Optimize a fully lowered plan using the built-in aggregate catalogue.
pub fn optimize(
    plan: UnifiedPlan,
    config: &OptimizerConfig,
) -> OptimizerResult<uqa_sql::plan::OwnedExecutablePlan> {
    optimize_with_aggregates_and_statistics(
        plan,
        config,
        &NoRegisteredAggregates,
        &NoSourceStatistics,
    )
}

/// Optimize a fully lowered plan while classifying engine-local aggregates.
pub fn optimize_with_aggregates(
    plan: UnifiedPlan,
    config: &OptimizerConfig,
    aggregates: &dyn AggregateClassifier,
) -> OptimizerResult<uqa_sql::plan::OwnedExecutablePlan> {
    optimize_with_aggregates_and_statistics(plan, config, aggregates, &NoSourceStatistics)
}

/// Optimize a fully lowered plan with caller-provided relation statistics.
pub fn optimize_with_statistics(
    plan: UnifiedPlan,
    config: &OptimizerConfig,
    statistics: &dyn SourceStatistics,
) -> OptimizerResult<uqa_sql::plan::OwnedExecutablePlan> {
    optimize_with_aggregates_and_statistics(plan, config, &NoRegisteredAggregates, statistics)
}

/// Optimize a fully lowered plan while classifying engine-local aggregates
/// and costing join orders from the engine's relation statistics.
pub fn optimize_with_aggregates_and_statistics(
    plan: UnifiedPlan,
    config: &OptimizerConfig,
    aggregates: &dyn AggregateClassifier,
    statistics: &dyn SourceStatistics,
) -> OptimizerResult<uqa_sql::plan::OwnedExecutablePlan> {
    let plan = super::owned::optimize_caller(
        uqa_sql::plan::MutableExecutablePlan::uncontrolled(plan),
        config,
        aggregates,
    )?;
    super::join_reorder::reorder_caller_plan(
        plan,
        statistics,
        &config.production,
        config.enable_join_reordering,
    )
}

/// Optimize a mutable admitted plan without converting its constructor owners to ordinary storage.
pub fn optimize_owned_with_aggregates_and_statistics(
    plan: uqa_sql::plan::MutableExecutablePlan,
    config: &OptimizerConfig<'_>,
    aggregates: &dyn AggregateClassifier,
    statistics: &dyn SourceStatistics,
) -> OptimizerResult<uqa_sql::plan::MutableExecutablePlan> {
    let plan = super::owned::optimize(plan, config, aggregates)?;
    super::join_reorder::reorder_owned_plan(
        plan,
        statistics,
        &config.production,
        config.enable_join_reordering,
    )
}
