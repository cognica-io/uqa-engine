//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    identity::{RoleBinding, RoleSubject},
    RoleDefinition, RoleIdentity, RoleMembership, RoleMembershipKey,
};
use crate::ast::RoleAttribute;
use crate::catalog::roles::RoleMembershipCatalog;
use crate::catalog::roles::{RoleDefinitions, RoleMemberships};
use crate::SQLError;
use uqa_core::Value;

pub mod command;
mod production;
pub use production::role_inherits_with_control;
pub(crate) use production::role_reaches_from;
mod grants;
#[cfg(test)]
pub(crate) mod test_support;

pub fn role_is_superuser(roles: &RoleDefinitions, role: &(impl RoleSubject + ?Sized)) -> bool {
    role.role_definition(roles)
        .is_some_and(|definition| definition.has(RoleAttribute::Superuser))
}

pub fn require_role_attribute_authority(
    roles: &RoleDefinitions,
    current: &(impl RoleSubject + ?Sized),
    attributes: impl IntoIterator<Item = RoleAttribute>,
    action: &str,
) -> Result<(), SQLError> {
    let current_role = current
        .role_definition(roles)
        .ok_or_else(|| insufficient_privilege(&format!("permission denied to {action}")))?;
    if current_role.has(RoleAttribute::Superuser) {
        return Ok(());
    }
    for attribute in attributes {
        let restricted = matches!(
            attribute,
            RoleAttribute::Superuser
                | RoleAttribute::CreateRole
                | RoleAttribute::CreateDatabase
                | RoleAttribute::Replication
                | RoleAttribute::BypassRLS
        );
        if restricted && !current_role.has(attribute) {
            return Err(insufficient_privilege(&format!(
                "permission denied to {action}"
            )));
        }
    }
    Ok(())
}

pub fn role_has_admin(
    memberships: &RoleMemberships,
    member: RoleIdentity,
    role: RoleIdentity,
) -> bool {
    memberships.values().any(|membership| {
        membership.member.identity() == member
            && membership.role.identity() == role
            && membership.admin_option
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RolePrivilegeCheck {
    Member,
    Usage,
    Set,
    Admin,
}

pub fn resolve_pg_has_role_identifier(
    value: &Value,
    roles: &RoleDefinitions,
) -> Result<Option<String>, SQLError> {
    match value {
        Value::Str(name) | Value::FixedChar(name) => {
            if roles.contains_key(name) {
                Ok(Some(name.clone()))
            } else {
                Err(undefined_role(name))
            }
        }
        Value::Int(oid) => Ok(roles
            .values()
            .find(|role| role.oid == *oid)
            .map(|role| role.name.clone())),
        _ => Err(SQLError::TypeMismatch(
            "pg_has_role role arguments must be name or oid".into(),
        )),
    }
}

pub fn role_privilege_text(value: &Value) -> Result<&str, SQLError> {
    match value {
        Value::Str(privilege) | Value::FixedChar(privilege) => Ok(privilege),
        _ => Err(SQLError::TypeMismatch(
            "pg_has_role privilege argument must be text".into(),
        )),
    }
}

pub fn parse_pg_has_role_privileges(privileges: &str) -> Result<Vec<RolePrivilegeCheck>, SQLError> {
    privileges
        .split(',')
        .map(|privilege| {
            let privilege = privilege.trim();
            if [
                "MEMBER WITH ADMIN OPTION",
                "MEMBER WITH GRANT OPTION",
                "USAGE WITH ADMIN OPTION",
                "USAGE WITH GRANT OPTION",
                "SET WITH ADMIN OPTION",
                "SET WITH GRANT OPTION",
            ]
            .iter()
            .any(|candidate| privilege.eq_ignore_ascii_case(candidate))
            {
                return Ok(RolePrivilegeCheck::Admin);
            }
            if privilege.eq_ignore_ascii_case("MEMBER") {
                Ok(RolePrivilegeCheck::Member)
            } else if privilege.eq_ignore_ascii_case("USAGE") {
                Ok(RolePrivilegeCheck::Usage)
            } else if privilege.eq_ignore_ascii_case("SET") {
                Ok(RolePrivilegeCheck::Set)
            } else {
                Err(SQLError::Routine {
                    sqlstate: "22023".into(),
                    message: format!("unrecognized privilege type: \"{privilege}\""),
                })
            }
        })
        .collect()
}

pub fn pg_has_role_privilege(
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
    subject: Option<&(impl RoleSubject + ?Sized)>,
    target: Option<&str>,
    privilege: RolePrivilegeCheck,
) -> bool {
    let Some(subject) = subject else {
        return false;
    };
    if role_is_superuser(roles, subject) {
        return true;
    }
    let Some(target) = target else {
        return false;
    };
    let Some(subject) = subject.role_definition(roles) else {
        return false;
    };
    let Some(target) = roles.get(target) else {
        return false;
    };
    let (subject, target) = (subject.identity(), target.identity());
    match privilege {
        RolePrivilegeCheck::Member => role_reaches(memberships, subject, target, |_| true),
        RolePrivilegeCheck::Usage => {
            role_reaches(memberships, subject, target, |edge| edge.inherit_option)
        }
        RolePrivilegeCheck::Set => {
            role_reaches(memberships, subject, target, |edge| edge.set_option)
        }
        RolePrivilegeCheck::Admin => role_has_transitive_admin(memberships, subject, target),
    }
}

pub fn role_has_transitive_admin(
    memberships: &dyn RoleMembershipCatalog,
    member: RoleIdentity,
    role: RoleIdentity,
) -> bool {
    find_admin(memberships, member, role, |_| true).is_some()
}

fn find_admin(
    memberships: &dyn RoleMembershipCatalog,
    member: RoleIdentity,
    role: RoleIdentity,
    usable: impl Fn(&RoleMembership) -> bool,
) -> Option<RoleIdentity> {
    if member == role {
        return None;
    }
    crate::catalog::work::inline(production::find_membership(
        memberships,
        member,
        usable,
        |entry| match entry {
            production::MembershipVisit::Grant(grant)
                if grant.role.identity() == role && grant.admin_option =>
            {
                Some(grant.member.identity())
            }
            _ => None,
        },
        &uqa_core::memory::ProductionControl::uncontrolled(),
        &mut (),
    ))
    .expect("uncontrolled role traversal")
}

pub fn role_reaches(
    memberships: &dyn RoleMembershipCatalog,
    member: RoleIdentity,
    role: RoleIdentity,
    usable: impl Fn(&RoleMembership) -> bool,
) -> bool {
    visit_reachable_roles(memberships, member, usable, |candidate| candidate == role)
}

/// Visit each role in membership order, stopping once the caller has its answer.
pub(crate) fn visit_reachable_roles(
    memberships: &dyn RoleMembershipCatalog,
    member: RoleIdentity,
    usable: impl Fn(&RoleMembership) -> bool,
    visit: impl FnMut(RoleIdentity) -> bool,
) -> bool {
    crate::catalog::work::inline(production::visit_reachable_roles_from(
        memberships,
        member,
        usable,
        visit,
        &uqa_core::memory::ProductionControl::uncontrolled(),
        &mut (),
    ))
    .expect("uncontrolled role traversal")
}

pub fn role_can_set(
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
    member: &(impl RoleSubject + ?Sized),
    role: &str,
) -> bool {
    let Some(member) = member.role_definition(roles) else {
        return false;
    };
    member.has(RoleAttribute::Superuser)
        || roles.get(role).is_some_and(|role| {
            role_reaches(memberships, member.identity(), role.identity(), |edge| {
                edge.set_option
            })
        })
}

pub fn role_inherits(
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
    member: &(impl RoleSubject + ?Sized),
    role: &(impl RoleSubject + ?Sized),
) -> bool {
    let Some(member) = member.role_definition(roles) else {
        return false;
    };
    member.has(RoleAttribute::Superuser)
        || role.role_definition(roles).is_some_and(|role| {
            role_reaches(memberships, member.identity(), role.identity(), |edge| {
                edge.inherit_option
            })
        })
}

pub fn membership_error(message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: "0LP01".into(),
        message: message.into(),
    }
}

pub fn undefined_role(name: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42704".into(),
        message: format!("role \"{name}\" does not exist"),
    }
}

pub fn clear_membership_admin(
    memberships: &mut RoleMemberships,
    key: &RoleMembershipKey,
    cascade: bool,
) -> Result<(), SQLError> {
    if memberships
        .edit(key, |existing| {
            existing.admin_option = false;
            Ok(())
        })?
        .is_none()
    {
        return Ok(());
    }
    revoke_dependent_memberships(memberships, key.role, key.member, cascade)
}

pub fn revoke_membership(
    memberships: &mut RoleMemberships,
    key: &RoleMembershipKey,
    cascade: bool,
    check_dependents: bool,
) -> Result<(), SQLError> {
    let Some(admin_option) = memberships.get(key).map(|existing| existing.admin_option) else {
        return Ok(());
    };
    memberships.remove(key)?;
    if check_dependents && admin_option {
        revoke_dependent_memberships(memberships, key.role, key.member, cascade)?;
    }
    Ok(())
}

pub fn revoke_dependent_memberships(
    memberships: &mut RoleMemberships,
    role: RoleIdentity,
    former_admin: RoleIdentity,
    cascade: bool,
) -> Result<(), SQLError> {
    if role_has_admin(memberships, former_admin, role) {
        return Ok(());
    }
    let dependent = memberships
        .iter()
        .filter(|(_, membership)| {
            membership.role.identity() == role && membership.grantor.identity() == former_admin
        })
        .map(|(key, _)| *key)
        .collect::<Vec<_>>();
    if dependent.is_empty() {
        return Ok(());
    }
    if !cascade {
        return Err(SQLError::Routine {
            sqlstate: "2BP01".into(),
            message: "dependent privileges exist".into(),
        });
    }
    for key in dependent {
        revoke_membership(memberships, &key, true, true)?;
    }
    Ok(())
}

pub fn insufficient_privilege(message: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42501".into(),
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::insert_membership;
    use super::*;
    use crate::ast::RoleMembershipOptions;

    fn role(name: &str, index: usize) -> RoleDefinition {
        RoleDefinition::from_create(
            &crate::ast::CreateRoleStmt {
                name: name.into(),
                attributes: uqa_core::memory::OwnedSet::new(),
                connection_limit: -1,
                credentials: crate::ast::RoleCredentialOptions::default(),
                in_roles: Vec::new(),
                role_members: Vec::new(),
                admin_members: Vec::new(),
            },
            20_001 + index as i64,
            [index as u8 + 1; 16],
        )
    }

    fn membership(
        memberships: &mut RoleMemberships,
        roles: &RoleDefinitions,
        role: &str,
        member: &str,
        options: (bool, bool, bool),
    ) {
        insert_membership(
            memberships,
            role,
            member,
            "uqa",
            RoleMembershipOptions {
                admin: Some(options.0),
                inherit: Some(options.1),
                set: Some(options.2),
            },
            roles,
        )
        .unwrap();
    }

    #[test]
    fn database_owner_membership_follows_the_owning_database_without_a_grant_row() {
        use uqa_core::catalog_role::PredefinedRole;
        let mut roles = RoleDefinitions::initial_catalog();
        for (index, name) in ["old_owner", "new_owner", "delegate"]
            .into_iter()
            .enumerate()
        {
            roles.insert(name.into(), role(name, index)).unwrap();
        }
        let mut grants = RoleMemberships::initial_catalog();
        membership(
            &mut grants,
            &roles,
            "old_owner",
            "delegate",
            (false, true, false),
        );
        let mut first_database =
            crate::catalog::security::database::BoundDatabaseSecurity::bootstrap();
        first_database.role_owner = roles["old_owner"].identity();
        let mut second_database = first_database.clone();
        second_database.role_owner = roles["new_owner"].identity();
        let previous = grants.for_database(Some(&first_database));
        let next = grants.for_database(Some(&second_database));
        let has = |graph: &dyn RoleMembershipCatalog, subject: &str, privilege| {
            pg_has_role_privilege(
                &roles,
                graph,
                Some(subject),
                Some(PredefinedRole::DATABASE_OWNER.name),
                privilege,
            )
        };
        for privilege in [
            RolePrivilegeCheck::Member,
            RolePrivilegeCheck::Usage,
            RolePrivilegeCheck::Set,
        ] {
            assert!(has(&previous, "old_owner", privilege));
            assert!(!has(&previous, "new_owner", privilege));
            assert!(!has(&next, "old_owner", privilege));
            assert!(has(&next, "new_owner", privilege));
        }
        assert!(has(&previous, "delegate", RolePrivilegeCheck::Usage));
        assert!(!has(&previous, "delegate", RolePrivilegeCheck::Set));
        assert!(!has(&previous, "old_owner", RolePrivilegeCheck::Admin));
        assert!(!has(&next, "delegate", RolePrivilegeCheck::Usage));
        assert!(std::ptr::eq(previous.grants(), next.grants()));
        assert!(!has(&grants, "old_owner", RolePrivilegeCheck::Member));
        assert!(grants
            .values()
            .all(|grant| grant.role.identity() != PredefinedRole::DATABASE_OWNER.identity));
    }

    #[test]
    fn pg_has_role_privilege_names_include_lists_and_admin_aliases() {
        assert_eq!(
            parse_pg_has_role_privileges(" member, USAGE , set ").unwrap(),
            vec![
                RolePrivilegeCheck::Member,
                RolePrivilegeCheck::Usage,
                RolePrivilegeCheck::Set,
            ]
        );
        for privilege in [
            "MEMBER WITH ADMIN OPTION",
            "USAGE WITH GRANT OPTION",
            "SET WITH ADMIN OPTION",
        ] {
            assert_eq!(
                parse_pg_has_role_privileges(privilege).unwrap(),
                vec![RolePrivilegeCheck::Admin]
            );
        }
        assert_eq!(
            parse_pg_has_role_privileges("ADMIN")
                .unwrap_err()
                .sqlstate(),
            Some("22023")
        );
    }

    #[test]
    fn pg_has_role_checks_member_usage_set_and_transitive_admin_independently() {
        let roles = RoleDefinitions::try_from_iter(
            [
                "parent",
                "middle",
                "leaf",
                "noinherit",
                "admin",
                "admin_leaf",
            ]
            .into_iter()
            .enumerate()
            .map(|(index, name)| (name.into(), role(name, index)))
            .chain([("uqa".into(), RoleDefinition::bootstrap())]),
        )
        .unwrap();
        let mut memberships = RoleMemberships::new();
        for (target, member, options) in [
            ("parent", "middle", (false, true, false)),
            ("middle", "leaf", (false, true, true)),
            ("parent", "noinherit", (false, false, true)),
            ("parent", "admin", (true, false, false)),
            ("admin", "admin_leaf", (false, false, false)),
        ] {
            membership(&mut memberships, &roles, target, member, options);
        }

        assert!(pg_has_role_privilege(
            &roles,
            &memberships,
            Some("leaf"),
            Some("parent"),
            RolePrivilegeCheck::Member
        ));
        assert!(pg_has_role_privilege(
            &roles,
            &memberships,
            Some("leaf"),
            Some("parent"),
            RolePrivilegeCheck::Usage
        ));
        assert!(!pg_has_role_privilege(
            &roles,
            &memberships,
            Some("leaf"),
            Some("parent"),
            RolePrivilegeCheck::Set
        ));
        assert!(!pg_has_role_privilege(
            &roles,
            &memberships,
            Some("noinherit"),
            Some("parent"),
            RolePrivilegeCheck::Usage
        ));
        assert!(pg_has_role_privilege(
            &roles,
            &memberships,
            Some("noinherit"),
            Some("parent"),
            RolePrivilegeCheck::Set
        ));
        assert!(pg_has_role_privilege(
            &roles,
            &memberships,
            Some("admin_leaf"),
            Some("parent"),
            RolePrivilegeCheck::Admin
        ));
        assert!(!pg_has_role_privilege(
            &roles,
            &memberships,
            Some("parent"),
            Some("parent"),
            RolePrivilegeCheck::Admin
        ));
        assert!(pg_has_role_privilege(
            &roles,
            &memberships,
            Some("uqa"),
            None,
            RolePrivilegeCheck::Member
        ));
    }
}
