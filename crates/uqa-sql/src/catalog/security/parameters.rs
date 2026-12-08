//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Configuration parameter ACLs store grants that differ from the bootstrap owner's default.

use super::{
    object_acl::UsageGrantRoles,
    object_grants::{self, InquiryArguments, ObjectGrants},
    rights::{ObjectRights, Privilege},
};
use crate::{
    ast::GrantTableStmt,
    catalog::{
        named_definitions::{sealed, CapturedNamedDefinitions, NamedDefinitions, StoredDefinition},
        roles::{identity::RoleSubject, RoleDefinitions, RoleMembershipCatalog, RoleReference},
    },
    plan::copy::SyntaxProduction,
    semantics::parameters::catalog::parameter_key_with_control,
    SQLError, SQLNotice,
};
use std::collections::BTreeSet;
use uqa_core::{
    catalog_role::{BoundACLEntry, RoleIdentity},
    memory::{Produced, ProductionControl},
    Value,
};

pub(in crate::catalog) const PARAMETER_RIGHTS: ObjectRights =
    ObjectRights::of(&[Privilege::Set, Privilege::AlterSystem]);
pub type ParameterGrants = NamedDefinitions<ParameterPermissions>;
pub type CapturedParameterGrants = CapturedNamedDefinitions<ParameterPermissions>;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ParameterPermissions {
    pub oid: u32,
    pub acl: Vec<BoundACLEntry<ObjectRights>>,
}

impl sealed::Definition for ParameterPermissions {}

impl StoredDefinition for ParameterPermissions {
    fn is_temporary(&self, _: &str) -> bool {
        false
    }

    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        let output = SyntaxProduction::new(*control);
        let acl = super::capture::acl_entries(&self.acl, &output)?;
        output.finish(Self { oid: self.oid, acl })
    }
}

impl ParameterPermissions {
    pub(in crate::catalog) fn validate_header(
        &self,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        use crate::semantics::parameters::{catalog::find_parameter, custom::valid_custom_name};
        if self.oid < crate::catalog::oids::FIRST_NORMAL_OBJECT_ID
            || Self::is_default(&self.acl)
            || parameter_key_with_control(name, control)?.as_str() != name
            || (find_parameter(name).is_none() && !valid_custom_name(name))
        {
            return Err(SQLError::Internal("invalid parameter ACL tuple".into()));
        }
        Ok(())
    }

    fn is_default(entries: &[BoundACLEntry<ObjectRights>]) -> bool {
        matches!(entries, [entry] if entry.role == Some(RoleIdentity::BOOTSTRAP)
            && entry.grantor == RoleIdentity::BOOTSTRAP
            && entry.privileges == PARAMETER_RIGHTS && entry.grant_options.is_empty())
    }

    /// Removing the last explicit grant retires this parameter's catalog tuple.
    fn remove_role_grants(&mut self, roles: &BTreeSet<RoleIdentity>) -> Result<bool, SQLError> {
        object_grants::remove_role_grants(
            RoleIdentity::BOOTSTRAP,
            &mut self.acl,
            PARAMETER_RIGHTS,
            roles,
        )?;
        Ok(Self::is_default(&self.acl))
    }
}

impl ParameterGrants {
    /// Revoke grants to and through roles named by DROP OWNED, including dependent grant options.
    pub fn remove_role_grants(
        &mut self,
        name: &str,
        roles: &BTreeSet<RoleIdentity>,
    ) -> Result<(), SQLError> {
        if let Some(stored) = self.get(name) {
            let mut next = stored.clone();
            if next.remove_role_grants(roles)? {
                self.remove(name)?;
            } else if next != *stored {
                self.insert(name.to_owned(), next)?;
            }
        }
        Ok(())
    }

    fn access(&self, name: &str) -> ObjectGrants<'_, ObjectRights> {
        ObjectGrants {
            owner: RoleIdentity::BOOTSTRAP,
            acl: self.get(name).map(|row| row.acl.as_slice()),
            rights: PARAMETER_RIGHTS,
        }
    }

    /// Test the object's grant independently of the parameter context that may allow anyone to set it.
    pub fn permits_set(
        &self,
        name: &str,
        roles: &RoleDefinitions,
        memberships: &dyn RoleMembershipCatalog,
        subject: &(impl RoleSubject + ?Sized),
        control: &ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        let key = parameter_key_with_control(name, control)?;
        self.access(&key)
            .allows(roles, memberships, subject, Privilege::Set, false, control)
    }

    /// Evaluate the parameter ACL independently of its context and of whether the name is defined.
    pub fn has_privilege(
        &self,
        arguments: &[Value],
        current: &RoleReference,
        roles: &RoleDefinitions,
        memberships: &dyn RoleMembershipCatalog,
        control: &ProductionControl<'_>,
    ) -> Result<Value, SQLError> {
        let function = super::privilege_inquiries::ObjectPrivilegeFunction::Parameter.name();
        let Some(input) = InquiryArguments::parse(function, arguments, control)? else {
            return Ok(Value::Null);
        };
        let modes = input.rights(PARAMETER_RIGHTS, control)?;
        let subject = input.subject(roles, current, control)?;
        let Value::Str(name) = input.target else {
            return Err(SQLError::TypeMismatch(format!(
                "{function} parameter must be text"
            )));
        };
        let key = parameter_key_with_control(name, control)?;
        self.access(&key)
            .allows_any(roles, memberships, subject.as_deref(), modes, control)
            .map(Value::Bool)
    }

    pub fn requested(statement: &GrantTableStmt) -> Result<ObjectRights, SQLError> {
        PARAMETER_RIGHTS.requested(
            &statement.privileges,
            "parameter",
            "column privileges are only valid for relations",
        )
    }

    /// Apply one resolved target to the statement's private catalog. The first non-default grant receives an OID, subsequent grants retain it, and restoring the default removes the tuple.
    pub fn change_acl(
        &mut self,
        name: &str,
        statement: &GrantTableStmt,
        requested: ObjectRights,
        subjects: &UsageGrantRoles<'_>,
        notices: &mut Vec<SQLNotice>,
        new_oid: impl FnOnce(&Self) -> Result<u32, SQLError>,
    ) -> Result<(), SQLError> {
        let previous_oid = self.get(name).map(|row| row.oid);
        if previous_oid.is_none() && !statement.is_grant {
            return Ok(());
        }
        let acl =
            self.access(name)
                .change(statement, requested, subjects, "parameter", name, notices)?;
        if self.get(name).is_some_and(|row| row.acl == acl) {
            return Ok(());
        }
        if ParameterPermissions::is_default(&acl) {
            self.remove(name)?;
        } else {
            let oid = match previous_oid {
                Some(oid) => oid,
                None => new_oid(self)?,
            };
            self.insert(name.to_owned(), ParameterPermissions { oid, acl })?;
        }
        Ok(())
    }
}

mod stored;

#[cfg(test)]
mod tests;
