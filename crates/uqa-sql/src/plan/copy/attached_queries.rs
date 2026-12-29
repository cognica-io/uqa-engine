//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Enclosing sources and set operations transfer admitted child roots without copying discarded bodies.

use super::{Copying, Result};
use crate::plan::{OwnedQueryPlan, QueryPlan, RelationalPlan, SourcePlan};
use crate::SQLError;
use uqa_core::memory::{Produced, ProductionControl};

impl SourcePlan {
    /// Copy a subquery source's declaration while transferring the selected executable body and its root allocation.
    pub fn copy_with_query(
        &self,
        query: OwnedQueryPlan,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>> {
        control.check()?;
        let Self::Subquery {
            captured_output,
            lateral,
            alias,
            column_aliases,
            ..
        } = self
        else {
            return Err(SQLError::Internal(
                "query attachment requires a subquery source".into(),
            ));
        };
        let query = query.into_produced_box(control)?;
        let mut copying = Copying::new(*control);
        let source = Self::Subquery {
            captured_output: *captured_output,
            lateral: *lateral,
            body: copying.take(query),
            alias: copying.optional_text(alias.as_deref())?,
            column_aliases: copying.texts(column_aliases)?,
        };
        copying.finish(source)
    }
}

impl QueryPlan {
    /// Retain a set operation's declarations and clauses while transferring both independently optimized query inputs.
    pub fn copy_with_set_inputs(
        &self,
        left: OwnedQueryPlan,
        right: OwnedQueryPlan,
        control: &ProductionControl<'_>,
    ) -> Result<OwnedQueryPlan> {
        control.check()?;
        if !matches!(&self.root, RelationalPlan::SetOp { .. }) {
            return Err(SQLError::Internal(
                "set input attachment requires a set operation".into(),
            ));
        }
        let left = left.into_produced_box(control)?;
        let right = right.into_produced_box(control)?;
        let mut copying = Copying::new(*control);
        let query = copying.query_fields_using(self, |copying| {
            copying.set_operation_using(
                &self.root,
                |copying| Ok(copying.take(left)),
                |copying| Ok(copying.take(right)),
            )
        })?;
        OwnedQueryPlan::from_produced(copying.finish(query)?, control)
    }
}
