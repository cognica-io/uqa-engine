//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Evaluate `has_largeobject_privilege` with the catalog snapshot selected by the requested rights.

use super::{LargeObjectPrivilege, LargeObjectPrivileges, LargeObjects};
use crate::{
    catalog::roles::{identity::RoleSubject, RoleDefinitions, RoleMemberships, RoleReference},
    SQLError,
};
use uqa_core::{catalog_acl::AclGrantee, memory::ProductionControl, Value};

pub struct LargeObjectPrivilegeInquiry<'a> {
    pub current: &'a RoleReference,
    pub roles: &'a RoleDefinitions,
    pub memberships: &'a RoleMemberships,
    pub compatibility_privileges: bool,
}

impl LargeObjectPrivilegeInquiry<'_> {
    pub fn check(
        &self,
        arguments: &[Value],
        control: &ProductionControl<'_>,
        objects: impl FnOnce(bool) -> LargeObjects,
    ) -> Result<Value, SQLError> {
        const NAME: &str = "has_largeobject_privilege";
        control.check()?;
        if arguments.contains(&Value::Null) {
            return Ok(Value::Null);
        }
        let (subject, target, privilege) = match arguments {
            [oid, text] => (Some(self.current.clone()), oid, text),
            [role, oid, text] => (
                super::super::role_bindings::bind_inquiry_subject(role, self.roles, NAME)?,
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
        let mut rights = LargeObjectPrivileges::default();
        let mut options = LargeObjectPrivileges::default();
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
            privilege.set(
                if grant_option {
                    &mut options
                } else {
                    &mut rights
                },
                true,
            );
        }
        // An UPDATE request sees the current catalog tuple. Other requests use the active snapshot.
        let objects = objects(rights.update);
        let Some(object) = u32::try_from(*oid).ok().and_then(|oid| objects.get(&oid)) else {
            return Ok(Value::Null);
        };
        if self.compatibility_privileges {
            return Ok(Value::Bool(true));
        }
        for (requested, grant_option) in [(rights, false), (options, true)] {
            for right in [LargeObjectPrivilege::Select, LargeObjectPrivilege::Update] {
                if right.granted_by(requested)
                    && object.allows(
                        self.roles,
                        self.memberships,
                        subject,
                        right,
                        grant_option,
                        control,
                    )?
                {
                    return Ok(Value::Bool(true));
                }
            }
        }
        Ok(Value::Bool(false))
    }
}
