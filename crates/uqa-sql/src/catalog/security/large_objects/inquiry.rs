//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Evaluate all overloads of has_largeobject_privilege against one catalog generation.

use super::{LargeObjectPrivilege, LargeObjects};
use crate::{
    catalog::roles::{identity::RoleSubject, RoleDefinitions, RoleMemberships, RoleReference},
    SQLError,
};
use uqa_core::{catalog_acl::AclGrantee, memory::ProductionControl, Value};

impl LargeObjects {
    pub fn has_privilege(
        &self,
        current: &RoleReference,
        roles: &RoleDefinitions,
        memberships: &RoleMemberships,
        arguments: &[Value],
        control: &ProductionControl<'_>,
    ) -> Result<Value, SQLError> {
        const NAME: &str = "has_largeobject_privilege";
        control.check()?;
        if arguments.contains(&Value::Null) {
            return Ok(Value::Null);
        }
        let (subject, target, privilege) = match arguments {
            [oid, text] => (Some(current.clone()), oid, text),
            [role, oid, text] => (
                super::super::role_bindings::bind_inquiry_subject(role, roles, NAME)?,
                oid,
                text,
            ),
            _ => {
                return Err(SQLError::BadArity {
                    name: NAME.into(),
                    expected: "2 or 3".into(),
                    actual: arguments.len(),
                })
            }
        };
        let Value::Int(oid) = target else {
            return Err(SQLError::TypeMismatch(format!("{NAME} target must be oid")));
        };
        let Value::Str(text) = privilege else {
            return Err(SQLError::TypeMismatch(format!(
                "{NAME} privilege must be text"
            )));
        };
        let subject: &dyn RoleSubject = subject
            .as_ref()
            .map_or(&AclGrantee::Public as &dyn RoleSubject, |role| role);
        let object = u32::try_from(*oid).ok().and_then(|oid| self.get(&oid));
        let mut allowed = false;
        for item in text.split(',') {
            control.check()?;
            let item = item.trim_matches(|ch: char| ch.is_ascii_whitespace());
            let (privilege, grant_option) = if item.eq_ignore_ascii_case("SELECT") {
                (LargeObjectPrivilege::Select, false)
            } else if item.eq_ignore_ascii_case("SELECT WITH GRANT OPTION") {
                (LargeObjectPrivilege::Select, true)
            } else if item.eq_ignore_ascii_case("UPDATE") {
                (LargeObjectPrivilege::Update, false)
            } else if item.eq_ignore_ascii_case("UPDATE WITH GRANT OPTION") {
                (LargeObjectPrivilege::Update, true)
            } else {
                return Err(SQLError::Routine {
                    sqlstate: "22023".into(),
                    message: format!("unrecognized privilege type: \"{item}\""),
                });
            };
            if let Some(object) = object {
                allowed |= object.allows(
                    roles,
                    memberships,
                    subject,
                    privilege,
                    grant_option,
                    control,
                )?;
            }
        }
        Ok(object.map_or(Value::Null, |_| Value::Bool(allowed)))
    }
}
