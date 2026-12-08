//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Role binding and ACL mode evaluation shared by object privilege inquiries.

use super::{ObjectGrants, ObjectRights};
use crate::{
    catalog::roles::{
        identity::RoleSubject, RoleDefinitions, RoleMembershipCatalog, RoleReference,
    },
    SQLError,
};
use std::borrow::Cow;
use uqa_core::{catalog_acl::ACLGrantee, memory::ProductionControl, Value};

pub(in crate::catalog::security) struct InquiryArguments<'a> {
    function: &'a str,
    role: Option<&'a Value>,
    pub target: &'a Value,
    privileges: &'a Value,
}

impl<'a> InquiryArguments<'a> {
    pub(in crate::catalog::security) fn parse(
        function: &'a str,
        arguments: &'a [Value],
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>, SQLError> {
        control.check()?;
        if arguments.contains(&Value::Null) {
            return Ok(None);
        }
        let (role, target, privileges) = match arguments {
            [target, privileges] => (None, target, privileges),
            [role, target, privileges] => (Some(role), target, privileges),
            _ => {
                return Err(SQLError::BadArity {
                    name: function.into(),
                    expected: "2 or 3".into(),
                    actual: arguments.len(),
                })
            }
        };
        Ok(Some(Self {
            function,
            role,
            target,
            privileges,
        }))
    }

    pub(in crate::catalog::security) fn subject<'r>(
        &self,
        roles: &RoleDefinitions,
        current: &'r RoleReference,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Cow<'r, RoleReference>>, SQLError> {
        let Some(value) = self.role else {
            return Ok(Some(Cow::Borrowed(current)));
        };
        Ok(
            super::super::role_bindings::bind_inquiry_subject_with_control(
                value,
                roles,
                self.function,
                control,
            )?
            .map(Cow::Owned),
        )
    }

    pub(in crate::catalog::security) fn rights(
        &self,
        allowed: ObjectRights,
        control: &ProductionControl<'_>,
    ) -> Result<(ObjectRights, ObjectRights), SQLError> {
        let Value::Str(text) = self.privileges else {
            return Err(SQLError::TypeMismatch(format!(
                "{} privilege must be text",
                self.function
            )));
        };
        allowed.inquiry(text, control)
    }
}

impl<P: Copy + Into<ObjectRights>> ObjectGrants<'_, P> {
    pub(in crate::catalog::security) fn allows_any(
        &self,
        roles: &RoleDefinitions,
        memberships: &dyn RoleMembershipCatalog,
        subject: Option<&RoleReference>,
        (rights, options): (ObjectRights, ObjectRights),
        control: &ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        let subject: &dyn RoleSubject =
            subject.map_or(&ACLGrantee::Public as &dyn RoleSubject, |role| role);
        for (requested, grant_option) in [(rights, false), (options, true)] {
            for right in requested.iter() {
                if self.allows(roles, memberships, subject, right, grant_option, control)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
