//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Source analysis and the optional generic executable have separate lifetimes in the prepared statement cache.

use super::PreparedStatementPlan;
use uqa_core::memory::{AllocationObserver, ObserveAllocations};
use uqa_core::ValueRetentionError;

/// Separate allocation owners within one cached statement. Shared payloads remain borrowed from the cache.
#[derive(Clone, Copy)]
pub enum PreparedPlanAllocations<'a> {
    Source(&'a PreparedStatementPlan),
    Generic(&'a PreparedStatementPlan),
}

impl ObserveAllocations for PreparedPlanAllocations<'_> {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        let source = match *self {
            Self::Source(plan) => plan,
            Self::Generic(plan) => {
                observer.child(&plan.plan)?;
                return observer.child(&plan.generic_domains);
            }
        };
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
        } = source;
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

impl PreparedStatementPlan {
    pub fn allocation_parts(
        &self,
    ) -> (
        PreparedPlanAllocations<'_>,
        Option<PreparedPlanAllocations<'_>>,
    ) {
        (
            PreparedPlanAllocations::Source(self),
            self.plan
                .as_ref()
                .map(|_| PreparedPlanAllocations::Generic(self)),
        )
    }
}
