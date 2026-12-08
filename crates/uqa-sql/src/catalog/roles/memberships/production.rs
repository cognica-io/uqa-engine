//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Role reachability keeps the queue and visited identities in the invoking allowance.

use super::{RoleAttribute, RoleIdentity, RoleMembership};
use crate::catalog::roles::{RoleDefinitions, RoleMemberships};
use crate::{catalog::roles::identity::RoleSubject, SQLError};
use uqa_core::memory::{ProductionControl, ProductionMap, ProductionVec};

pub fn role_inherits_with_control(
    roles: &RoleDefinitions,
    memberships: &RoleMemberships,
    member: &(impl RoleSubject + ?Sized),
    role: &(impl RoleSubject + ?Sized),
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let Some(member) = member.role_definition_with_control(roles, control)? else {
        return Ok(false);
    };
    if member.has(RoleAttribute::Superuser) {
        return Ok(true);
    }
    let Some(role) = role.role_definition_with_control(roles, control)? else {
        return Ok(false);
    };
    role_reaches_with_control(memberships, member.identity(), role.identity(), control)
}

fn role_reaches_with_control(
    memberships: &RoleMemberships,
    member: RoleIdentity,
    role: RoleIdentity,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    crate::catalog::work::inline(role_reaches_from(
        memberships,
        member,
        role,
        control,
        &mut (),
    ))
}

pub(crate) async fn role_reaches_from(
    memberships: &RoleMemberships,
    member: RoleIdentity,
    role: RoleIdentity,
    control: &ProductionControl<'_>,
    work: &mut impl crate::catalog::work::Work,
) -> Result<bool, SQLError> {
    visit_reachable_roles_from(
        memberships,
        member,
        |edge| edge.inherit_option,
        |parent| parent == role,
        control,
        work,
    )
    .await
}

pub(super) async fn visit_reachable_roles_from(
    memberships: &RoleMemberships,
    member: RoleIdentity,
    usable: impl Fn(&RoleMembership) -> bool,
    mut visit: impl FnMut(RoleIdentity) -> bool,
    control: &ProductionControl<'_>,
    work: &mut impl crate::catalog::work::Work,
) -> Result<bool, SQLError> {
    Ok(find_membership(
        memberships,
        member,
        usable,
        |entry| match entry {
            MembershipVisit::Role(identity) => visit(identity).then_some(()),
            MembershipVisit::Grant(_) => None,
        },
        control,
        work,
    )
    .await?
    .is_some())
}

pub(super) enum MembershipVisit<'a> {
    Role(RoleIdentity),
    Grant(&'a RoleMembership),
}

/// Walk grants in breadth-first order. Inspect direct ADMIN options before filtering the edges that lead to the next role.
pub(super) async fn find_membership<T>(
    memberships: &RoleMemberships,
    member: RoleIdentity,
    usable: impl Fn(&RoleMembership) -> bool,
    mut select: impl FnMut(MembershipVisit<'_>) -> Option<T>,
    control: &ProductionControl<'_>,
    work: &mut impl crate::catalog::work::Work,
) -> Result<Option<T>, SQLError> {
    control.check()?;
    if let Some(found) = select(MembershipVisit::Role(member)) {
        return Ok(Some(found));
    }
    let mut queue = ProductionVec::new(*control);
    let mut visited = ProductionMap::new(*control);
    queue.push_copy(member)?;
    visited.insert_copy(member, ())?;
    let mut head = 0;
    while let Some(&current) = queue.get(head) {
        head += 1;
        let grants = memberships.values().map(MembershipVisit::Grant);
        let implicit = memberships
            .implicit_role(current)
            .map(MembershipVisit::Role);
        for entry in grants.chain(implicit) {
            work.checkpoint().await?;
            control.check()?;
            let parent = match entry {
                MembershipVisit::Grant(grant) => {
                    if grant.member.identity() != current {
                        continue;
                    }
                    if let Some(found) = select(MembershipVisit::Grant(grant)) {
                        return Ok(Some(found));
                    }
                    if !usable(grant) {
                        continue;
                    }
                    grant.role.identity()
                }
                MembershipVisit::Role(owner_role) => owner_role,
            };
            if visited.get(&parent).is_some() {
                continue;
            }
            if let Some(found) = select(MembershipVisit::Role(parent)) {
                return Ok(Some(found));
            }
            visited.insert_copy(parent, ())?;
            queue.push_copy(parent)?;
        }
    }
    control.check()?;
    Ok(None)
}

#[cfg(test)]
mod tests;
