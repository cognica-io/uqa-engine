//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{StoredPolicyPredicate, StoredRowPolicy, TableRowSecurity};
use crate::{ast::RowCommand, catalog::roles::RoleIdentity, SQLError};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

#[derive(Clone, Copy)]
pub enum PolicyPredicate {
    Using,
    WithCheck,
}

impl PolicyPredicate {
    fn expression(self, policy: &StoredRowPolicy) -> Option<&StoredPolicyPredicate> {
        match self {
            Self::Using => policy.using.as_deref(),
            Self::WithCheck => policy.check_predicate(),
        }
    }
}

#[derive(Clone, Copy)]
pub struct PolicyQualifier<'a> {
    pub name: &'a str,
    pub expression: &'a StoredPolicyPredicate,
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
                if !contains_clause(clauses.iter().copied(), clause, control)? {
                    clauses.push_copy(clause)?;
                }
            }
        }
        Ok(clauses.finish()?)
    }
}

/// A failed permissive group has no policy name. Each restrictive check retains the name used in the violation diagnostic.
#[derive(Clone, Copy)]
pub struct PolicyCheckClause<'a, 'p> {
    pub policy: Option<&'p str>,
    pub alternatives: &'a [PolicyQualifier<'p>],
}

impl<'p> PolicyQualifiers<'p> {
    /// `PostgreSQL` checks permissive alternatives first, then individual restrictive policies in name order.
    pub fn check_clauses<'a>(
        groups: impl IntoIterator<Item = &'a Self>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<PolicyCheckClause<'a, 'p>>>, SQLError>
    where
        'p: 'a,
    {
        let mut result: ProductionVec<'_, PolicyCheckClause<'a, 'p>> = ProductionVec::new(*control);
        for group in groups {
            if group.permissive.is_empty() {
                result.push_copy(PolicyCheckClause {
                    policy: None,
                    alternatives: &[],
                })?;
                continue;
            }
            let permissive = PolicyCheckClause {
                policy: None,
                alternatives: &group.permissive,
            };
            for clause in
                std::iter::once(permissive).chain(group.restrictive.iter().map(|qualifier| {
                    PolicyCheckClause {
                        policy: Some(qualifier.name),
                        alternatives: std::slice::from_ref(qualifier),
                    }
                }))
            {
                if !contains_clause(
                    result
                        .iter()
                        .filter(|previous| previous.policy == clause.policy)
                        .map(|previous| previous.alternatives),
                    clause.alternatives,
                    control,
                )? {
                    result.push_copy(clause)?;
                }
            }
        }
        Ok(result.finish()?)
    }
}

fn contains_clause<'a, 'p>(
    existing: impl IntoIterator<Item = &'a [PolicyQualifier<'p>]>,
    clause: &[PolicyQualifier<'_>],
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError>
where
    'p: 'a,
{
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
                || !policy.roles.try_includes(&mut inherits)?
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
