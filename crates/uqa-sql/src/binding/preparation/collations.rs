//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Report collation conflicts only after the containing query has completed type analysis.

use super::ownership::{AnalysisIdentity, AnalysisMap};
use crate::catalog::collations::derivation::Derivation;
use crate::plan::{CommandPlan, QueryPlan, RelationalPlan};
use crate::{SQLError, ScalarExpr};

/// Only conflicting inputs retain diagnostic metadata. Addresses identify borrowed syntax and are never dereferenced or retained in an executable plan.
#[derive(Default)]
pub(in crate::binding) struct PendingCollations(
    AnalysisMap<AnalysisIdentity<ScalarExpr>, Derivation>,
);

impl PendingCollations {
    pub(in crate::binding) fn new(control: &uqa_core::memory::ProductionControl<'_>) -> Self {
        Self(AnalysisMap::new(control))
    }
    pub(in crate::binding) fn append(&mut self, other: Self) {
        self.0.append(other.0);
    }
    pub(super) fn record(
        &mut self,
        expression: &ScalarExpr,
        selected: Derivation,
    ) -> Result<(), SQLError> {
        if selected.error_only() != Derivation::None {
            self.0
                .insert(AnalysisIdentity::from(expression), selected)?;
        }
        Ok(())
    }

    pub(super) fn record_target(
        &mut self,
        expression: &ScalarExpr,
        selected: Derivation,
    ) -> Result<(), SQLError> {
        if matches!(selected, Derivation::Conflict(..)) {
            self.0
                .insert_if_missing(AnalysisIdentity::from(expression), || Ok(selected))?;
        }
        Ok(())
    }

    pub(super) fn indeterminate_target(&self, expression: &ScalarExpr) -> bool {
        matches!(
            self.0.get(&AnalysisIdentity::from(expression)),
            Some(Derivation::Conflict(..) | Derivation::InvalidImplicit(..))
        )
    }

    pub(super) fn require_key(
        &mut self,
        expression: &ScalarExpr,
        selected: Derivation,
    ) -> Result<(), SQLError> {
        self.record(expression, selected.key())
    }

    pub(super) fn require_key_at(&mut self, expression: AnalysisIdentity<ScalarExpr>) {
        if let Some(selected) = self.0.get_mut(&expression) {
            *selected = selected.key();
        }
    }

    pub(in crate::binding) fn validate_expression(
        &self,
        expression: &ScalarExpr,
        routines: &dyn crate::routines::RoutineResolution,
    ) -> Result<(), SQLError> {
        crate::catalog::work::inline(self.validate_expression_with_work(
            expression,
            routines,
            &mut (),
        ))
    }

    pub(super) async fn validate_expression_with_work<W: crate::catalog::work::Work + Send>(
        &self,
        expression: &ScalarExpr,
        routines: &dyn crate::routines::RoutineResolution,
        work: &mut W,
    ) -> Result<(), SQLError> {
        use crate::ir::{
            children::Scope,
            observation::{visit_in, Decision},
        };
        if self.0.is_empty() {
            return Ok(());
        }
        let control = self.0.control();
        let mut validate = |node: &ScalarExpr| {
            if let Some(selected) = self.0.get(&AnalysisIdentity::from(node)) {
                selected.validate_in(routines.enum_labels())?;
            }
            Ok(Decision::Descend)
        };
        crate::catalog::work::nested!(
            W::MAY_SUSPEND,
            control,
            visit_in(expression, &control, work, Scope::Complete, &mut validate)
        )?;
        Ok(())
    }

    pub(in crate::binding) fn validate_query(
        &self,
        query: &QueryPlan,
        routines: &dyn crate::routines::RoutineResolution,
    ) -> Result<(), SQLError> {
        if self.0.is_empty() {
            return Ok(());
        }
        if let RelationalPlan::QueryBlock(block) = &query.root {
            // PostgreSQL assigns the target list (including clause-added target entries) before the join tree and its qualifications.
            for expression in block
                .projections
                .iter()
                .map(|p| &p.expr)
                .chain(block.order_by.iter().map(|o| &o.expr))
                .chain(block.group_by.iter())
                .chain(block.grouping_sets.iter().flatten())
                .chain(block.distinct_on.iter())
            {
                self.validate_expression(expression, routines)?;
            }
            for window in &block.windows {
                for expression in window.spec.expressions() {
                    self.validate_expression(expression, routines)?;
                }
            }
            if let Some(source) = &block.from {
                let mut result = Ok(());
                source.visit_scalar_expressions(&mut |expression| {
                    if result.is_ok() {
                        result = self.validate_expression(expression, routines);
                    }
                });
                result?;
            }
            for expression in block
                .r#where
                .iter()
                .chain(block.having.iter())
                .chain(block.offset.iter())
                .chain(block.limit.iter())
            {
                self.validate_expression(expression, routines)?;
            }
            return Ok(());
        }
        let mut result = Ok(());
        query.visit_scalar_expressions(&mut |expression| {
            if result.is_ok() {
                result = self.validate_expression(expression, routines);
            }
        });
        result
    }

    pub(super) fn validate_command(
        &self,
        command: &CommandPlan,
        routines: &dyn crate::routines::RoutineResolution,
    ) -> Result<(), SQLError> {
        if self.0.is_empty() {
            return Ok(());
        }
        let mut result = Ok(());
        command.visit_scalar_expressions(&mut |expression| {
            if result.is_ok() {
                result = self.validate_expression(expression, routines);
            }
        });
        result
    }
}
