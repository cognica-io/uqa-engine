//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Selected query inputs for retained physical construction keep their constructor leases.

use super::{Copying, Result};
use crate::plan::{AccessPathPlan, ComputePlan, QueryBlockPlan, QueryPlan, RelationalPlan};
use uqa_core::memory::{OwnedSet, Produced, ProductionControl};

impl QueryPlan {
    /// Copy the primary query after its WITH definitions have been installed in the lexical scope. Excluded declarations are never allocated; all primary metadata and nested query scopes retain their meaning.
    pub fn copy_primary_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>> {
        control.check()?;
        let mut copying = Copying::new(*control);
        let query =
            copying.query_fields_with_ctes(self, &[], |copying| copying.relational(&self.root))?;
        copying.finish(query)
    }

    /// Produce the ordering/slicing block of a set operation without copying either operand. Scalar-query slots remain in the same order as their original expressions.
    pub fn set_ordering_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<QueryBlockPlan>> {
        control.check()?;
        let RelationalPlan::SetOp {
            order_by,
            limit,
            offset,
            with_ties,
            subqueries,
            ..
        } = &self.root
        else {
            return Err(crate::SQLError::Internal(
                "set ordering requires a set-operation root".into(),
            ));
        };
        let mut copying = Copying::new(*control);
        let order_by = copying.map(order_by.iter(), Copying::order)?;
        let limit = copying.optional_scalar(limit.as_deref())?;
        let offset = copying.optional_scalar(offset.as_deref())?;
        let subqueries = copying.map(subqueries.iter(), Copying::query)?;
        let block = QueryBlockPlan {
            scan_column_aliases: Vec::new(),
            deferred_outer_rewrites: Vec::new(),
            privilege_columns: OwnedSet::new(),
            privilege_subqueries: Vec::new(),
            grouping_targets: Vec::new(),
            projections: Vec::new(),
            from: None,
            r#where: None,
            compute: ComputePlan::Project,
            group_by: Vec::new(),
            grouping_sets: Vec::new(),
            group_distinct: false,
            having: None,
            order_by,
            limit,
            with_ties: *with_ties,
            offset,
            distinct: false,
            distinct_on: Vec::new(),
            subqueries,
            access: AccessPathPlan::Row,
            locking: Vec::new(),
            windows: Vec::new(),
        };
        copying.finish(block)
    }
}
