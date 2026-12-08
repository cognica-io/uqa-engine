//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Prepare role-dependent mutations without retaining registry guards across waits.

use super::locking::{RoleBinding, RoleDependencyLocks, RoleLockContext};
use std::collections::BTreeSet;
use uqa_sql::catalog::roles::{RoleDefinitions, RoleMembershipCatalog};
use uqa_sql::{
    catalog::roles::guards::{RoleDefinitionRead, RoleMembershipRead},
    SQLError, SQLNotice,
};

/// Object registry guards in the value release before memberships and role definitions when preflight is discarded.
pub struct RoleDependencyCandidate<'a, T> {
    pub value: T,
    pub memberships: RoleMembershipRead<'a>,
    pub roles: RoleDefinitionRead<'a>,
    pub dependencies: BTreeSet<String>,
}

#[cfg(test)]
mod tests;

pub fn prepare_role_dependencies<'a, T>(
    context: &RoleLockContext<'_>,
    prepare_writer: impl FnMut() -> Result<(), SQLError>,
    mut prepare: impl FnMut() -> Result<RoleDependencyCandidate<'a, T>, SQLError>,
) -> Result<RoleDependencyCandidate<'a, T>, SQLError> {
    prepare_role_dependencies_with_notices(context, prepare_writer, |_| prepare(), drop)
}

/// Publish the final ACL evaluation's notices, including warnings preceding a terminal error.
pub(crate) fn prepare_role_dependencies_with_notices<'a, T>(
    context: &RoleLockContext<'_>,
    prepare_writer: impl FnMut() -> Result<(), SQLError>,
    prepare: impl FnMut(&mut Vec<SQLNotice>) -> Result<RoleDependencyCandidate<'a, T>, SQLError>,
    emit: impl FnMut(SQLNotice),
) -> Result<RoleDependencyCandidate<'a, T>, SQLError> {
    prepare_dependencies(context, prepare_writer, prepare, |_| true, emit)
}

/// Retain a new object's owner until transaction completion, without lending registry guards to its remaining definition work.
pub fn retain_created_owner(
    context: RoleLockContext<'_>,
    owner: &RoleBinding,
) -> Result<(), SQLError> {
    drop(prepare_role_owner(
        context,
        owner,
        || Ok(()),
        |_, _, _| Ok(Some(())),
    )?);
    Ok(())
}

/// Bind the requested owner before the caller's relevant waits and retain that incarnation through publication.
pub fn prepare_role_owner<'a, T>(
    context: RoleLockContext<'a>,
    owner: &RoleBinding,
    prepare_writer: impl FnMut() -> Result<(), SQLError>,
    mut prepare: impl FnMut(
        &RoleDefinitions,
        &dyn RoleMembershipCatalog,
        &str,
    ) -> Result<Option<T>, SQLError>,
) -> Result<RoleDependencyCandidate<'a, Option<T>>, SQLError> {
    prepare_dependencies(
        &context,
        prepare_writer,
        |_| {
            let roles = context.roles.role_definitions();
            owner.revalidate(&roles)?;
            let memberships = context.roles.role_memberships();
            let name = owner.require_name(&roles)?;
            let value = prepare(&roles, &memberships, name)?;
            let dependencies = if value.is_some() {
                BTreeSet::from([name.to_owned()])
            } else {
                BTreeSet::new()
            };
            Ok(RoleDependencyCandidate {
                value,
                memberships,
                roles,
                dependencies,
            })
        },
        Option::is_some,
        drop,
    )
}

fn prepare_dependencies<'a, T>(
    context: &RoleLockContext<'_>,
    mut prepare_writer: impl FnMut() -> Result<(), SQLError>,
    mut prepare: impl FnMut(&mut Vec<SQLNotice>) -> Result<RoleDependencyCandidate<'a, T>, SQLError>,
    needs_writer: impl Fn(&T) -> bool,
    emit: impl FnMut(SQLNotice),
) -> Result<RoleDependencyCandidate<'a, T>, SQLError> {
    let mut held = RoleDependencyLocks::default();
    let mut writer_prepared = false;
    let mut notices = Vec::new();
    let result = loop {
        notices.clear();
        let candidate = match prepare(&mut notices) {
            Ok(candidate) => candidate,
            Err(error) => break Err(error),
        };
        let pending = held.missing(&candidate.roles, &candidate.dependencies)?;
        if !pending.is_empty() {
            drop(candidate);
            held.acquire(context, pending)?;
            writer_prepared = false;
        } else if writer_prepared || !needs_writer(&candidate.value) {
            break Ok(candidate);
        } else {
            drop(candidate);
            prepare_writer()?;
            writer_prepared = true;
        }
    };
    notices.into_iter().for_each(emit);
    result
}
