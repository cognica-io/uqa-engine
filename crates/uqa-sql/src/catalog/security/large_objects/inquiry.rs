//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Evaluate `has_largeobject_privilege` with the catalog snapshot selected by the requested rights.

use super::LargeObjects;
use crate::{
    ast::DefaultACLObject,
    catalog::security::{object_grants::InquiryArguments, rights::Privilege},
};
use crate::{
    catalog::roles::{RoleDefinitions, RoleMembershipCatalog, RoleReference},
    SQLError,
};
use uqa_core::{memory::ProductionControl, Value};

pub struct LargeObjectPrivilegeInquiry<'a> {
    pub current: &'a RoleReference,
    pub roles: &'a RoleDefinitions,
    pub memberships: &'a dyn RoleMembershipCatalog,
    pub compatibility_privileges: bool,
}

impl LargeObjectPrivilegeInquiry<'_> {
    pub fn check(
        &self,
        arguments: &[Value],
        control: &ProductionControl<'_>,
        objects: impl FnOnce(bool) -> LargeObjects,
    ) -> Result<Value, SQLError> {
        const NAME: &str =
            crate::catalog::security::privilege_inquiries::ObjectPrivilegeFunction::LargeObject
                .name();
        let Some(input) = InquiryArguments::parse(NAME, arguments, control)? else {
            return Ok(Value::Null);
        };
        let subject = input.subject(self.roles, self.current, control)?;
        let Value::Int(oid) = input.target else {
            return Err(SQLError::TypeMismatch(format!("{NAME} target must be oid")));
        };
        let modes = input.rights(DefaultACLObject::LargeObject.rights(), control)?;
        // An UPDATE request sees the current catalog tuple. Other requests use the active snapshot.
        let objects = objects(modes.0.contains(Privilege::Update));
        let Some(object) = u32::try_from(*oid).ok().and_then(|oid| objects.get(&oid)) else {
            return Ok(Value::Null);
        };
        if self.compatibility_privileges {
            return Ok(Value::Bool(true));
        }
        object
            .grants()
            .allows_any(
                self.roles,
                self.memberships,
                subject.as_deref(),
                modes,
                control,
            )
            .map(Value::Bool)
    }
}
