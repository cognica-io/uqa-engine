//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Source analysis and the optional generic executable have separate lifetimes in the prepared statement cache.

use super::PreparedStatementPlan;
use uqa_core::memory::{
    AllocationObserver, AllocationUsage, ObserveAllocations, ProductionControl,
};
use uqa_core::ValueRetentionError;

/// Byte extents and block counts for the source and its cached generic executable.
pub struct PreparedPlanMemory {
    pub source: (AllocationUsage, usize),
    pub generic: Option<(AllocationUsage, usize)>,
}

struct Source<'a>(&'a PreparedStatementPlan);
struct Generic<'a>(&'a PreparedStatementPlan);

impl ObserveAllocations for Source<'_> {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        let PreparedStatementPlan {
            definition_identity,
            composite_inputs,
            source_plan,
            logical_plan,
            effective_search_path,
            dependencies,
            dependency_snapshot,
            parameter_types,
            result_schema,
            source_sql,
            needs_analysis: _,
            plan: _,
            prepared_at_micros: _,
            from_sql: _,
            generic_plans: _,
            custom_plans: _,
            generic_domains: _,
            generic_cost: _,
            total_custom_cost: _,
        } = self.0;
        observer.child(definition_identity)?;
        observer.child(composite_inputs)?;
        observer.child(source_plan)?;
        observer.child(logical_plan)?;
        observer.child(effective_search_path)?;
        observer.child(dependencies)?;
        observer.child(dependency_snapshot)?;
        observer.child(parameter_types)?;
        observer.child(result_schema)?;
        observer.child(source_sql)
    }
}

impl ObserveAllocations for Generic<'_> {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.child(&self.0.plan)?;
        observer.child(&self.0.generic_domains)
    }
}

impl PreparedStatementPlan {
    pub fn memory(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<PreparedPlanMemory, crate::SQLError> {
        let [source, generic] =
            AllocationUsage::measure_parts([&Source(self), &Generic(self)], control)?;
        Ok(PreparedPlanMemory {
            source,
            generic: self.plan.as_ref().map(|_| generic),
        })
    }
}
