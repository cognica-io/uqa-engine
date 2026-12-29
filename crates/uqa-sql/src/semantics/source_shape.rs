//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Source qualifiers, outer-join nullability, and subquery dependencies.

use super::from_qualifier_set;
use crate::plan::SourcePlan;
use crate::ScalarExpr;
use std::collections::BTreeSet;
mod production;
pub use production::{
    visit_outer_join_nullable_qualifiers_with_control, visit_source_qualifiers_with_control,
};

/// Qualifiers whose rows can be synthesized as NULLs by an outer join cannot
/// receive an arbitrary WHERE predicate before that join. A predicate such as
/// `right.id IS NULL` accepts the synthesized row; pushing it into the right
/// scan first can remove a real match, manufacture a NULL-extended row, and
/// turn a non-result into a result. Keep predicates on these qualifiers above
/// the outer join unless a separate rewrite has first reduced it to an inner
/// join.
pub fn outer_join_nullable_qualifiers(from: &SourcePlan) -> BTreeSet<String> {
    let SourcePlan::Join {
        left,
        right,
        kind,
        alias,
        ..
    } = from
    else {
        return BTreeSet::new();
    };
    let left_nullable = outer_join_nullable_qualifiers(left);
    let right_nullable = outer_join_nullable_qualifiers(right);
    if let Some(alias) = alias {
        let nullable = matches!(
            kind,
            crate::ast::JoinKind::Left | crate::ast::JoinKind::Right | crate::ast::JoinKind::Full
        ) || !left_nullable.is_empty()
            || !right_nullable.is_empty();
        return if nullable {
            BTreeSet::from([alias.clone()])
        } else {
            BTreeSet::new()
        };
    }
    let mut nullable = left_nullable;
    nullable.extend(right_nullable);
    match kind {
        crate::ast::JoinKind::Left => nullable.extend(from_qualifier_set(right)),
        crate::ast::JoinKind::Right => nullable.extend(from_qualifier_set(left)),
        crate::ast::JoinKind::Full => {
            nullable.extend(from_qualifier_set(left));
            nullable.extend(from_qualifier_set(right));
        }
        crate::ast::JoinKind::Inner | crate::ast::JoinKind::Cross => {}
    }
    nullable
}

pub fn collect_from_qualifiers(from: &SourcePlan, out: &mut Vec<String>) {
    match from {
        crate::plan::SourcePlan::RetainedRows(_) => {}
        SourcePlan::Join {
            left, right, alias, ..
        } => {
            if let Some(alias) = alias {
                out.push(alias.clone());
            } else {
                collect_from_qualifiers(left, out);
                collect_from_qualifiers(right, out);
            }
        }
        SourcePlan::Table { .. }
        | SourcePlan::Values { .. }
        | SourcePlan::Function { .. }
        | SourcePlan::FunctionGroup { .. }
        | SourcePlan::Subquery { .. } => {
            if let Some(qualifier) = from.visible_qualifier() {
                out.push(qualifier.to_string());
            }
        }
    }
}

pub fn collect_subquery_ids(expression: &ScalarExpr, output: &mut BTreeSet<usize>) {
    expression.visit(&mut |node| {
        if let Some(id) = subquery_reference(node) {
            output.insert(id);
        }
    });
}

/// Track which scalar-query slots have already been visited in their owning
/// expression scope. Rewritten expressions can reference a slot more than once.
pub(crate) struct SubquerySlots<'a>(uqa_core::memory::ProductionSmallVec<'a, [bool; 8]>);

impl<'a> SubquerySlots<'a> {
    pub(crate) fn new(
        count: usize,
        control: uqa_core::memory::ProductionControl<'a>,
    ) -> Result<Self, crate::SQLError> {
        let mut slots = uqa_core::memory::ProductionSmallVec::new(control);
        for _ in 0..count {
            slots.push(false)?;
        }
        Ok(Self(slots))
    }
    pub(crate) fn contains(&self, index: usize) -> bool {
        self.0[index]
    }
    pub(crate) fn observe(
        &mut self,
        expression: &ScalarExpr,
        control: &uqa_core::memory::ProductionControl<'_>,
        mut visit: impl FnMut(usize) -> Result<(), crate::SQLError>,
    ) -> Result<(), crate::SQLError> {
        if self.0.is_empty() {
            return Ok(());
        }
        expression.try_visit(&mut |node| {
            control.check()?;
            if let Some(slot) = subquery_reference(node) {
                let seen = self.0.get_mut(slot).ok_or_else(|| {
                    crate::SQLError::Internal(format!("missing subquery slot {slot}"))
                })?;
                if !*seen {
                    visit(slot)?;
                    *seen = true;
                }
            }
            Ok(true)
        })
    }
}

pub(crate) fn subquery_reference(node: &ScalarExpr) -> Option<usize> {
    match node {
        ScalarExpr::ScalarSubquery(id)
        | ScalarExpr::ArraySubquery(id)
        | ScalarExpr::Exists { subquery: id, .. }
        | ScalarExpr::InSubquery { subquery: id, .. }
        | ScalarExpr::QuantifiedSubquery { subquery: id, .. } => Some(*id),
        _ => None,
    }
}

pub fn collect_frame_bound_subquery_ids(
    bound: &crate::ScalarFrameBound,
    output: &mut BTreeSet<usize>,
) {
    match bound {
        crate::ScalarFrameBound::Preceding(expression)
        | crate::ScalarFrameBound::Following(expression) => {
            collect_subquery_ids(expression, output);
        }
        crate::ScalarFrameBound::UnboundedPreceding
        | crate::ScalarFrameBound::UnboundedFollowing
        | crate::ScalarFrameBound::CurrentRow => {}
    }
}
