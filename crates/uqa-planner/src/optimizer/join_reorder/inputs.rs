//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrow join inputs and retain admitted predicate-reference buffers during selection.

use super::{RelationMetadata, ScalarExpr, SourcePlan};
use crate::join_graph::MAX_JOIN_RELATIONS;
use uqa_core::memory::{ProductionControl, ProductionSmallVec, ProductionVec};

/// Resolve only demanded column names in the eligible join's at most 64 existing column maps. Unknown and ambiguous names both remain unresolved.
pub(super) struct ColumnOwners<'a> {
    relations: &'a [RelationMetadata<'a>],
    aliases: [(&'a str, usize); MAX_JOIN_RELATIONS],
}

impl<'a> ColumnOwners<'a> {
    pub(super) fn new(relations: &'a [RelationMetadata<'a>]) -> Self {
        let mut aliases = [("", 0); MAX_JOIN_RELATIONS];
        for (index, relation) in relations.iter().enumerate() {
            aliases[index] = (relation.alias.as_ref(), index);
        }
        aliases[..relations.len()].sort_unstable_by_key(|(name, _)| *name);
        Self { relations, aliases }
    }

    pub(super) fn contains_alias(&self, alias: &str) -> bool {
        self.alias_index(alias).is_some()
    }

    pub(super) fn alias_index(&self, alias: &str) -> Option<usize> {
        self.aliases[..self.relations.len()]
            .binary_search_by_key(&alias, |(name, _)| *name)
            .ok()
            .map(|index| self.aliases[index].1)
    }

    pub(super) fn resolve(&self, column: &str) -> Option<(&'a str, &'a str)> {
        let mut owner = None;
        for relation in self.relations {
            if let Some((name, _)) = relation.column_stats.get_key_value(column) {
                if owner.is_some() {
                    return None;
                }
                owner = Some((relation.alias.as_ref(), name.as_str()));
            }
        }
        owner
    }
}

enum JoinInput<'a> {
    Join {
        strategy: uqa_sql::plan::JoinExecutionStrategy,
        reorderable: bool,
    },
    Atom(&'a SourcePlan),
    Condition(&'a ScalarExpr),
}

/// Stop at a scope boundary. Visit each join before its operands and each ON
/// predicate after both operands, preserving binding and predicate order.
fn visit_join_inputs<'a>(
    mut source: &'a SourcePlan,
    control: &ProductionControl<'_>,
    mut visit: impl FnMut(JoinInput<'a>) -> Result<bool, uqa_sql::SQLError>,
) -> Result<bool, uqa_sql::SQLError> {
    enum Pending<'a> {
        Right(&'a SourcePlan, Option<&'a ScalarExpr>),
        Condition(&'a ScalarExpr),
    }
    let mut pending = ProductionSmallVec::<[Pending<'_>; MAX_JOIN_RELATIONS]>::new(*control);
    loop {
        control.check()?;
        if let SourcePlan::Join {
            left,
            right,
            kind: uqa_sql::ast::JoinKind::Inner | uqa_sql::ast::JoinKind::Cross,
            alias: None,
            on,
            using,
            natural,
            lateral,
            column_aliases,
            strategy,
            ..
        } = source
        {
            if !visit(JoinInput::Join {
                strategy: *strategy,
                reorderable: using.is_none() && !natural && !lateral && column_aliases.is_empty(),
            })? {
                return Ok(false);
            }
            pending.push(Pending::Right(right, on.as_ref()))?;
            source = left;
            continue;
        }
        if !visit(JoinInput::Atom(source))? {
            return Ok(false);
        }
        loop {
            match pending.pop() {
                None => return Ok(true),
                Some(Pending::Right(right, condition)) => {
                    if let Some(on) = condition {
                        pending.push(Pending::Condition(on))?;
                    }
                    source = right;
                    break;
                }
                Some(Pending::Condition(on)) => {
                    if !visit(JoinInput::Condition(on))? {
                        return Ok(false);
                    }
                }
            }
        }
    }
}

pub(crate) fn contains_planned_join(
    source: &SourcePlan,
    control: &ProductionControl<'_>,
) -> Result<bool, uqa_sql::SQLError> {
    let all_automatic = visit_join_inputs(source, control, |input| {
        Ok(match input {
            JoinInput::Join { strategy, .. } => {
                strategy == uqa_sql::plan::JoinExecutionStrategy::Auto
            }
            // A non-reorderable join can still have a selected strategy in this scope.
            // A range alias hides the whole subtree from the surrounding query.
            JoinInput::Atom(SourcePlan::Join {
                strategy,
                alias: None,
                ..
            }) => *strategy == uqa_sql::plan::JoinExecutionStrategy::Auto,
            _ => true,
        })
    })?;
    Ok(!all_automatic)
}

pub(super) fn flatten_reorderable_inner_join<'p>(
    source: &'p SourcePlan,
    atoms: &mut ProductionSmallVec<'_, [&'p SourcePlan; MAX_JOIN_RELATIONS]>,
    predicates: &mut ProductionVec<'_, &'p ScalarExpr>,
    control: &ProductionControl<'_>,
) -> Result<bool, uqa_sql::SQLError> {
    visit_join_inputs(source, control, |input| {
        match input {
            JoinInput::Join { reorderable, .. } => return Ok(reorderable),
            JoinInput::Condition(on) => collect_conjuncts(on, predicates, control)?,
            JoinInput::Atom(atom @ (SourcePlan::Table { .. } | SourcePlan::Function { .. }))
                if atoms.len() < MAX_JOIN_RELATIONS =>
            {
                atoms.push(atom)?;
            }
            JoinInput::Atom(_) => return Ok(false),
        }
        Ok(true)
    })
}

pub(super) fn collect_conjuncts<'p>(
    expression: &'p ScalarExpr,
    output: &mut ProductionVec<'_, &'p ScalarExpr>,
    control: &ProductionControl<'_>,
) -> Result<(), uqa_sql::SQLError> {
    uqa_sql::semantics::visit_filter_parts_with_control(expression, control, &mut |part| {
        output.push_copy(part)?;
        Ok(())
    })
}

pub(super) type PredicateGroups<'p, 'c> =
    [Option<ProductionVec<'c, &'p ScalarExpr>>; MAX_JOIN_RELATIONS];

/// The eligible join's existing 64-relation domain bounds the alias index and bucket headers; only predicate references require growing storage.
pub(super) fn local_predicate_groups<'p, 'c>(
    relations: &[RelationMetadata<'_>],
    predicates: &[&'p ScalarExpr],
    column_owners: &ColumnOwners<'_>,
    control: &ProductionControl<'c>,
) -> Result<PredicateGroups<'p, 'c>, uqa_sql::SQLError> {
    control.check()?;
    let mut groups = std::array::from_fn(|_| None);
    for (position, _) in relations.iter().enumerate() {
        groups[position] = Some(ProductionVec::new(*control));
    }
    for predicate in predicates {
        control.check()?;
        let mut alias = None;
        if !collect_local_alias(predicate, column_owners, &mut alias) {
            continue;
        }
        let Some(alias) = alias else {
            continue;
        };
        let Some(position) = column_owners.alias_index(alias) else {
            continue;
        };
        groups[position]
            .as_mut()
            .expect("indexed relation bucket")
            .push_copy(*predicate)?;
    }
    Ok(groups)
}

fn collect_local_alias<'a>(
    expression: &'a ScalarExpr,
    column_owners: &ColumnOwners<'a>,
    output: &mut Option<&'a str>,
) -> bool {
    expression
        .try_visit(&mut |node| {
            let alias = match node {
                ScalarExpr::Column(column) => column_owners.resolve(column).ok_or(())?.0,
                ScalarExpr::QualifiedColumn { qualifier, .. }
                    if column_owners.contains_alias(qualifier) =>
                {
                    qualifier.as_str()
                }
                ScalarExpr::QualifiedColumn { .. }
                | ScalarExpr::Default
                | ScalarExpr::Star
                | ScalarExpr::QualifiedStar(_)
                | ScalarExpr::Position(_)
                | ScalarExpr::InternalColumn(_)
                | ScalarExpr::WindowCall { .. }
                | ScalarExpr::ScalarSubquery(_)
                | ScalarExpr::ArraySubquery(_)
                | ScalarExpr::Exists { .. }
                | ScalarExpr::InSubquery { .. }
                | ScalarExpr::QuantifiedSubquery { .. } => return Err(()),
                _ => return Ok(true),
            };
            if output.is_some_and(|previous| previous != alias) {
                return Err(());
            }
            *output = Some(alias);
            Ok(false)
        })
        .is_ok()
}
