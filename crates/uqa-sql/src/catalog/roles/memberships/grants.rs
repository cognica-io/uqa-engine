//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Membership authorization, grantor selection and administration graph integrity.

use super::{
    find_admin, insufficient_privilege, membership_error, revoke_membership, role_has_admin,
    role_has_transitive_admin, role_is_superuser, role_reaches, RoleBinding, RoleIdentity,
    RoleSubject, SQLError,
};
use crate::ast::RoleMembershipOptions;
use crate::catalog::roles::{RoleDefinitions, RoleMembershipCatalog};
use std::collections::BTreeSet;
use uqa_core::catalog_role::PredefinedRole;

pub(super) fn require_group_authority(
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
    current: &(impl RoleSubject + ?Sized),
    target: &RoleBinding,
) -> Result<(), SQLError> {
    if role_is_superuser(roles, current)
        || (!role_is_superuser(roles, target)
            && current.role_definition(roles).is_some_and(|role| {
                role_has_transitive_admin(memberships, role.identity(), target.identity())
            }))
    {
        Ok(())
    } else {
        Err(insufficient_privilege("permission denied to alter role"))
    }
}

pub(super) fn select_grantor(
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
    current: &(impl RoleSubject + ?Sized),
    target: &RoleBinding,
    requested_grantor: Option<&RoleBinding>,
    is_grant: bool,
) -> Result<RoleBinding, SQLError> {
    let role = &target.name;
    if is_grant && target.identity() == PredefinedRole::DATABASE_OWNER.identity {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: format!("role \"{role}\" cannot have explicit members"),
        });
    }
    let action = if is_grant { "grant" } else { "revoke" };
    let denied =
        || insufficient_privilege(&format!("permission denied to {action} role \"{role}\""));
    let current_role = current.role_definition(roles).ok_or_else(denied)?;
    let superuser = role_is_superuser(roles, current);
    if !superuser
        && (role_is_superuser(roles, target)
            || !role_has_transitive_admin(memberships, current_role.identity(), target.identity()))
    {
        return Err(denied());
    }
    if let Some(grantor) = requested_grantor {
        let may_act = superuser
            || role_reaches(
                memberships,
                current_role.identity(),
                grantor.identity(),
                |edge| edge.inherit_option,
            );
        let may_grant = grantor.identity() == RoleIdentity::BOOTSTRAP
            || (grantor.identity() != target.identity()
                && role_has_admin(memberships.grants(), grantor.identity(), target.identity()));
        let name = &grantor.name;
        if !may_act || (is_grant && !may_grant) {
            return Err(insufficient_privilege(&if is_grant {
                format!("permission denied to grant privileges as role \"{name}\"")
            } else {
                format!("permission denied to revoke privileges granted by role \"{name}\"")
            }));
        }
        return Ok(grantor.clone());
    }
    let grantor = if superuser {
        RoleIdentity::BOOTSTRAP
    } else {
        find_admin(
            memberships,
            current_role.identity(),
            target.identity(),
            |edge| edge.inherit_option,
        )
        .ok_or_else(|| SQLError::Routine {
            sqlstate: "XX000".into(),
            message: "no possible grantors".into(),
        })?
    };
    let definition = grantor.role_definition(roles).ok_or_else(|| {
        SQLError::Internal(format!("cache lookup failed for role {}", grantor.oid))
    })?;
    RoleBinding::from_definition(definition)
}

pub(super) fn validate_grant(
    memberships: &dyn RoleMembershipCatalog,
    role: &RoleBinding,
    grantor: &RoleBinding,
    members: &[RoleBinding],
    options: RoleMembershipOptions,
) -> Result<(), SQLError> {
    for member in members {
        if member.identity() == PredefinedRole::DATABASE_OWNER.identity {
            return Err(SQLError::Routine {
                sqlstate: "0A000".into(),
                message: format!("role \"{}\" cannot be a member of any role", member.name),
            });
        }
        if role_reaches(memberships, role.identity(), member.identity(), |_| true) {
            return Err(membership_error(format!(
                "role \"{}\" is a member of role \"{}\"",
                role.name, member.name
            )));
        }
    }
    if options.admin != Some(true) || grantor.identity() == RoleIdentity::BOOTSTRAP {
        return Ok(());
    }
    let circular = || membership_error("ADMIN option cannot be granted back to your own grantor");
    if members
        .iter()
        .any(|member| member.identity() == RoleIdentity::BOOTSTRAP)
    {
        return Err(circular());
    }
    // Remove every proposed recipient and its dependent grants together. A separate surviving ADMIN source is required for the grantor.
    let mut remaining = memberships.grants().clone();
    let recipients = members
        .iter()
        .map(RoleBinding::identity)
        .collect::<BTreeSet<_>>();
    let removed = remaining
        .keys()
        .filter(|key| key.role == role.identity() && recipients.contains(&key.member))
        .copied()
        .collect::<Vec<_>>();
    for key in removed {
        revoke_membership(&mut remaining, &key, true, true)?;
    }
    if !role_has_admin(&remaining, grantor.identity(), role.identity()) {
        return Err(circular());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
