//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind catalog role references once and project names from their retained incarnations.

use crate::catalog::roles::RoleDefinitions;
use crate::{
    catalog::roles::{identity::RoleBinding, RoleDefinition, RoleIdentity, RoleReference},
    SQLError,
};
use uqa_core::{memory::ProductionControl, Value};

/// PUBLIC and absent role OIDs have no role binding but still receive PUBLIC privileges.
pub(super) fn bind_inquiry_subject(
    value: &Value,
    roles: &RoleDefinitions,
    function: &str,
) -> Result<Option<RoleReference>, SQLError> {
    bind_inquiry_subject_with_control(value, roles, function, &ProductionControl::uncontrolled())
}

pub(super) fn bind_inquiry_subject_with_control(
    value: &Value,
    roles: &RoleDefinitions,
    function: &str,
    control: &ProductionControl<'_>,
) -> Result<Option<RoleReference>, SQLError> {
    control.check()?;
    let role = match value {
        Value::Str(name) | Value::FixedChar(name) if name == "public" => None,
        Value::Str(name) | Value::FixedChar(name) => {
            Some(roles.get(name).ok_or_else(|| SQLError::Routine {
                sqlstate: "42704".into(),
                message: format!("role \"{name}\" does not exist"),
            })?)
        }
        Value::Int(oid) => {
            let mut found = None;
            for role in roles.values() {
                control.check()?;
                if role.oid == *oid {
                    found = Some(role);
                    break;
                }
            }
            found
        }
        other => {
            return Err(SQLError::TypeMismatch(format!(
                "{function} role must be name or oid, got {other:?}"
            )))
        }
    };
    role.map(|role| RoleReference::from_definition_with_control(role, control))
        .transpose()
}

pub(super) fn bind_role(
    roles: &RoleDefinitions,
    name: &str,
    catalog: &str,
) -> Result<RoleIdentity, String> {
    let role = roles
        .get(name)
        .ok_or_else(|| format!("persisted {catalog} privileges reference missing role `{name}`"))?;
    RoleBinding::identity_from_definition(role).map_err(|error| error.to_string())
}

pub(super) fn role_name<'a>(
    roles: &'a RoleDefinitions,
    identity: RoleIdentity,
    catalog: &str,
) -> Result<&'a str, String> {
    role_definition_with_control(
        roles,
        identity,
        catalog,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .map(|role| role.name.as_str())
    .map_err(|error| match error {
        SQLError::Internal(message) => message,
        error => error.to_string(),
    })
}

pub(super) fn role_definition_with_control<'a>(
    roles: &'a RoleDefinitions,
    identity: RoleIdentity,
    catalog: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<&'a RoleDefinition, SQLError> {
    crate::catalog::work::inline(role_definition_from(
        roles,
        identity,
        catalog,
        control,
        &mut (),
    ))
}

pub(super) async fn role_definition_from<'a>(
    roles: &'a RoleDefinitions,
    identity: RoleIdentity,
    catalog: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
    work: &mut impl crate::catalog::work::Work,
) -> Result<&'a RoleDefinition, SQLError> {
    control.check()?;
    if !identity.is_valid() {
        return Err(SQLError::Internal(format!(
            "invalid persisted {catalog} role identity"
        )));
    }
    crate::catalog::roles::identity::find_identity(identity, roles, control, work)
        .await?
        .ok_or_else(|| {
            SQLError::Internal(format!(
                "persisted {catalog} privileges reference missing role incarnation {}",
                identity.oid
            ))
        })
}
