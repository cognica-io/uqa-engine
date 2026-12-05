//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{StoredRowPolicy, TableRowSecurity};
use crate::{
    ast::{Expr, RowCommand},
    catalog::roles::RoleIdentity,
    SQLError,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

#[derive(Clone, Copy)]
pub enum PolicyPredicate {
    Using,
    WithCheck,
}

impl PolicyPredicate {
    fn expression(self, policy: &StoredRowPolicy) -> Option<&Expr> {
        match self {
            Self::Using => policy.using.as_deref(),
            Self::WithCheck => policy.check_expression(),
        }
    }
}

#[derive(Clone, Copy)]
pub struct PolicyQualifier<'a> {
    pub name: &'a str,
    pub expression: &'a Expr,
}

/// A row must pass every restrictive predicate and at least one permissive predicate. A policy without a predicate contributes to neither list.
pub struct PolicyQualifiers<'a> {
    pub permissive: Produced<Vec<PolicyQualifier<'a>>>,
    pub restrictive: Produced<Vec<PolicyQualifier<'a>>>,
}

impl<'p> PolicyQualifiers<'p> {
    /// Each clause is an ordered disjunction. All clauses must pass. A column-free false clause represents a command with no permissive policy.
    pub fn using_clauses<'a>(
        groups: impl IntoIterator<Item = &'a Self>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<&'a [PolicyQualifier<'p>]>>, SQLError>
    where
        'p: 'a,
    {
        let mut clauses: ProductionVec<'_, &[PolicyQualifier<'p>]> = ProductionVec::new(*control);
        for group in groups {
            if group.permissive.is_empty() {
                clauses.push_copy(&[])?;
                continue;
            }
            for clause in group
                .restrictive
                .iter()
                .map(std::slice::from_ref)
                .chain(std::iter::once(&group.permissive[..]))
            {
                if !contains_clause(&clauses, clause, control)? {
                    clauses.push_copy(clause)?;
                }
            }
        }
        Ok(clauses.finish()?)
    }
}

fn contains_clause(
    existing: &[&[PolicyQualifier<'_>]],
    clause: &[PolicyQualifier<'_>],
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    for previous in existing {
        control.check()?;
        if previous.len() != clause.len() {
            continue;
        }
        let mut identical = true;
        for (left, right) in previous.iter().zip(clause) {
            control.check()?;
            if !std::ptr::eq(left.expression, right.expression)
                && left.expression != right.expression
            {
                identical = false;
                break;
            }
        }
        if identical {
            return Ok(true);
        }
    }
    Ok(false)
}

impl TableRowSecurity {
    pub fn qualifiers(
        &self,
        command: RowCommand,
        predicate: PolicyPredicate,
        mut inherits: impl FnMut(&RoleIdentity) -> Result<bool, SQLError>,
        control: &ProductionControl<'_>,
    ) -> Result<PolicyQualifiers<'_>, SQLError> {
        let mut permissive = ProductionVec::new(*control);
        let mut restrictive = ProductionVec::new(*control);
        for policy in &self.policies {
            control.check()?;
            if policy.command.is_some_and(|scope| scope != command)
                || !policy.roles.includes(&mut inherits)?
            {
                continue;
            }
            let Some(expression) = predicate.expression(policy) else {
                continue;
            };
            let qualifier = PolicyQualifier {
                name: &policy.name,
                expression,
            };
            if policy.permissive {
                permissive.push_copy(qualifier)?;
            } else {
                restrictive.push_copy(qualifier)?;
            }
        }
        // The relation cache prepends policies read in ascending name order. Restrictive checks are then explicitly sorted by name.
        let mut poll = || control.check();
        uqa_core::ordering::sort_by_with_control(
            permissive.as_mut_slice(),
            &mut poll,
            |left, right, _| Ok(right.name.cmp(left.name)),
        )?;
        uqa_core::ordering::sort_by_with_control(
            restrictive.as_mut_slice(),
            &mut poll,
            |left, right, _| Ok(left.name.cmp(right.name)),
        )?;
        Ok(PolicyQualifiers {
            permissive: permissive.finish()?,
            restrictive: restrictive.finish()?,
        })
    }
}
