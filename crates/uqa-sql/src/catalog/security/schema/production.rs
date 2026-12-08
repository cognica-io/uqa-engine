//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read persisted schema ACLs without materializing names or unowned traversal scratch.

use super::{RoleAttribute, SchemaACLPrivilege};
use crate::catalog::roles::{RoleDefinition, RoleDefinitions, RoleMembershipCatalog};
use crate::{
    catalog::{
        roles::{
            identity::{find_identity, RoleSubject},
            memberships::role_reaches_from,
            RoleIdentity, RoleReference,
        },
        security::BoundSchemaSecurity,
    },
    SQLError,
};
pub use uqa_core::catalog_schema::SchemaPrivilegeView;
use uqa_core::memory::ProductionControl;

impl<'a> From<&'a BoundSchemaSecurity> for SchemaPrivilegeView<'a> {
    fn from(security: &'a BoundSchemaSecurity) -> Self {
        Self {
            role_owner: security.role_owner,
            acl: security.acl.as_deref(),
        }
    }
}

pub fn role_has_schema_privilege_with_control(
    security: SchemaPrivilegeView<'_>,
    subject: &(impl RoleSubject + ?Sized),
    privilege: SchemaACLPrivilege,
    roles: &RoleDefinitions,
    memberships: &(impl RoleMembershipCatalog + ?Sized),
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    crate::catalog::work::inline(validate(security, roles, control, &mut ()))?;
    crate::catalog::work::inline(allowed(
        security,
        || subject.role_definition_with_control(roles, control),
        privilege,
        memberships,
        control,
        &mut (),
    ))
}

/// Check one native session subject under retained work, after validating the complete persisted ACL in its original order.
pub async fn role_has_schema_privilege_from_input(
    security: SchemaPrivilegeView<'_>,
    subject: &RoleReference,
    privilege: SchemaACLPrivilege,
    roles: &RoleDefinitions,
    memberships: &(impl RoleMembershipCatalog + ?Sized),
    control: &ProductionControl<'_>,
    input: &mut uqa_core::image_io::AsyncImageInput<'_>,
) -> Result<bool, SQLError> {
    validate(security, roles, control, input).await?;
    let subject = subject
        .role_definition_from_input(roles, control, input)
        .await?;
    allowed(
        security,
        || Ok(subject),
        privilege,
        memberships,
        control,
        input,
    )
    .await
}

async fn validate(
    security: SchemaPrivilegeView<'_>,
    roles: &RoleDefinitions,
    control: &ProductionControl<'_>,
    work: &mut impl crate::catalog::work::Work,
) -> Result<(), SQLError> {
    // Ordinary namespace lookup resolves every ACL reference before considering PUBLIC or superuser access.
    require_role(security.role_owner, roles, control, work).await?;
    for entry in security.acl.into_iter().flatten() {
        work.checkpoint().await?;
        control.check()?;
        if let Some(role) = entry.role {
            require_role(role, roles, control, work).await?;
        }
        require_role(entry.grantor, roles, control, work).await?;
    }
    Ok(())
}

async fn allowed<'a>(
    security: SchemaPrivilegeView<'_>,
    resolve_subject: impl Fn() -> Result<Option<&'a RoleDefinition>, SQLError>,
    privilege: SchemaACLPrivilege,
    memberships: &(impl RoleMembershipCatalog + ?Sized),
    control: &ProductionControl<'_>,
    work: &mut impl crate::catalog::work::Work,
) -> Result<bool, SQLError> {
    if resolve_subject()?.is_some_and(|role| role.has(RoleAttribute::Superuser)) {
        return Ok(true);
    }
    if let Some(acl) = security.acl {
        for entry in acl {
            work.checkpoint().await?;
            control.check()?;
            if entry.privileges.intersects(privilege.mask()) {
                let Some(role) = entry.role else {
                    return Ok(true);
                };
                if inherits(resolve_subject()?, role, memberships, control, work).await? {
                    return Ok(true);
                }
            }
        }
    } else if inherits(
        resolve_subject()?,
        security.role_owner,
        memberships,
        control,
        work,
    )
    .await?
    {
        return Ok(true);
    }
    for role in privilege.predefined_roles() {
        if inherits(
            resolve_subject()?,
            role.identity,
            memberships,
            control,
            work,
        )
        .await?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn inherits(
    subject: Option<&RoleDefinition>,
    role: RoleIdentity,
    memberships: &(impl RoleMembershipCatalog + ?Sized),
    control: &ProductionControl<'_>,
    work: &mut impl crate::catalog::work::Work,
) -> Result<bool, SQLError> {
    let Some(subject) = subject else {
        return Ok(false);
    };
    if subject.has(RoleAttribute::Superuser) {
        return Ok(true);
    }
    role_reaches_from(memberships, subject.identity(), role, control, work).await
}

async fn require_role(
    role: RoleIdentity,
    roles: &RoleDefinitions,
    control: &ProductionControl<'_>,
    work: &mut impl crate::catalog::work::Work,
) -> Result<(), SQLError> {
    control.check()?;
    if !role.is_valid() {
        return Err(SQLError::Internal(
            "invalid persisted schema role identity".into(),
        ));
    }
    if find_identity(role, roles, control, work).await?.is_none() {
        return Err(SQLError::Internal(format!(
            "persisted schema privileges reference missing role incarnation {}",
            role.oid
        )));
    }
    Ok(())
}

#[cfg(test)]
mod input_tests;
#[cfg(test)]
mod tests;
