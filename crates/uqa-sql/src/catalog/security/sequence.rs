//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Sequence ACL privilege sets, grant paths, and dependency-aware revocation.

use crate::catalog::roles::identity::RoleSubject;
use crate::catalog::roles::{RoleDefinitions, RoleMembershipCatalog};
use std::collections::BTreeSet;
use uqa_core::catalog_acl::ACLGrantee;

use crate::ast::{RoleAttribute, SequencePrivilege};
use crate::SQLError;
use uqa_core::catalog_sequence::{SequenceACLEntry, SequencePrivileges};

use super::SequenceSecurity;
use crate::catalog::roles::role_inherits;

pub(super) mod invariants;
pub use invariants::validate_sequence_security_invariants;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ACLPrivilege {
    Select,
    Update,
    Usage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrivilegeCheck {
    pub privilege: ACLPrivilege,
    pub grant_option: bool,
}

impl ACLPrivilege {
    fn relation_privilege(self) -> Option<super::table::TableACLPrivilege> {
        use super::table::TableACLPrivilege;
        match self {
            Self::Select => Some(TableACLPrivilege::Select),
            Self::Update => Some(TableACLPrivilege::Update),
            Self::Usage => None,
        }
    }

    pub const fn mask(self) -> SequencePrivileges {
        match self {
            Self::Select => SequencePrivileges {
                select: true,
                update: false,
                usage: false,
            },
            Self::Update => SequencePrivileges {
                select: false,
                update: true,
                usage: false,
            },
            Self::Usage => SequencePrivileges {
                select: false,
                update: false,
                usage: true,
            },
        }
    }
}

pub fn requested_acl_privileges(
    requested: &[SequencePrivilege],
) -> Result<Vec<ACLPrivilege>, SQLError> {
    requested
        .iter()
        .map(|privilege| match privilege {
            SequencePrivilege::Select => Ok(ACLPrivilege::Select),
            SequencePrivilege::Update => Ok(ACLPrivilege::Update),
            SequencePrivilege::Usage => Ok(ACLPrivilege::Usage),
            SequencePrivilege::ColumnsUnsupported => Err(SQLError::Routine {
                sqlstate: "0LP01".into(),
                message: "column privileges are only valid for relations".into(),
            }),
            SequencePrivilege::Unsupported(name) => Err(SQLError::Routine {
                sqlstate: "0LP01".into(),
                message: format!("invalid privilege type {name} for sequence"),
            }),
        })
        .collect()
}

pub fn parse_privilege_checks(value: &str) -> Result<Vec<PrivilegeCheck>, SQLError> {
    use super::rights::{parse_privilege_check, Privilege};
    value
        .split(',')
        .map(|item| {
            let (privilege, grant_option) = parse_privilege_check(item, |right| match right {
                Privilege::Select => Some(ACLPrivilege::Select),
                Privilege::Update => Some(ACLPrivilege::Update),
                Privilege::Usage => Some(ACLPrivilege::Usage),
                _ => None,
            })?;
            Ok(PrivilegeCheck {
                privilege,
                grant_option,
            })
        })
        .collect()
}

fn acl_grantor<'a>(entry: &'a SequenceACLEntry, owner: &'a str) -> &'a str {
    entry.grantor.as_deref().unwrap_or(owner)
}

fn materialize_acl(security: &mut SequenceSecurity) {
    if security.acl.is_none() {
        security.acl = Some(vec![SequenceACLEntry {
            role: security.role_owner.clone().into(),
            grantor: Some(security.role_owner.clone()),
            privileges: SequencePrivileges::ALL,
            grant_options: SequencePrivileges::default(),
        }]);
    }
}

fn grant_option_roles(security: &SequenceSecurity, privilege: ACLPrivilege) -> BTreeSet<String> {
    let mut reachable = BTreeSet::from([security.role_owner.clone()]);
    crate::catalog::work::inline(super::grant_paths::extend_from(
        &security.role_owner,
        security.acl.as_deref(),
        privilege,
        &mut reachable,
        &uqa_core::memory::ProductionControl::uncontrolled(),
        &mut (),
    ))
    .expect("uncontrolled sequence grant closure");
    reachable
}

impl super::grant_paths::Grant for SequenceACLEntry {
    type Privilege = ACLPrivilege;
    fn recipient(&self) -> Option<&str> {
        self.role.role_name()
    }
    fn grantor<'a>(&'a self, owner: &'a str) -> &'a str {
        acl_grantor(self, owner)
    }
    fn grants_option(&self, privilege: Self::Privilege) -> bool {
        self.grant_options.intersects(privilege.mask())
    }
}

pub fn select_acl_grantor(
    security: &SequenceSecurity,
    privilege: ACLPrivilege,
    current_user: &(impl RoleSubject + ?Sized),
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
) -> Option<String> {
    let current_user = current_user.role_name(roles)?;
    if role_inherits(roles, memberships, current_user, &security.role_owner) {
        return Some(security.role_owner.clone());
    }
    let grant_options = grant_option_roles(security, privilege);
    if grant_options.contains(current_user) {
        return Some(current_user.to_string());
    }
    security.acl.as_ref().and_then(|acl| {
        acl.iter()
            .filter_map(|entry| entry.role.role_name())
            .filter(|role| grant_options.contains(*role))
            .find(|role| role_inherits(roles, memberships, current_user, *role))
            .map(str::to_owned)
    })
}

pub fn role_has_privilege(
    security: &SequenceSecurity,
    subject: &(impl RoleSubject + ?Sized),
    check: PrivilegeCheck,
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
) -> bool {
    if subject
        .role_definition(roles)
        .is_some_and(|role| role.has(RoleAttribute::Superuser))
    {
        return true;
    }
    if check.grant_option {
        return grant_option_roles(security, check.privilege)
            .iter()
            .any(|role| role_inherits(roles, memberships, subject, role));
    }
    let allowed = match security.acl.as_ref() {
        None => role_inherits(roles, memberships, subject, &security.role_owner),
        Some(acl) => acl.iter().any(|entry| {
            entry.privileges.intersects(check.privilege.mask())
                && (entry.role.is_public()
                    || role_inherits(roles, memberships, subject, &entry.role))
        }),
    };
    allowed
        || check
            .privilege
            .relation_privilege()
            .and_then(super::table::TableACLPrivilege::predefined_role)
            .is_some_and(|role| role_inherits(roles, memberships, subject, &role))
}

pub fn grant_acl(
    security: &mut SequenceSecurity,
    privilege: ACLPrivilege,
    grantees: &[ACLGrantee],
    grantor: &str,
    grant_option: bool,
) {
    materialize_acl(security);
    let owner = security.role_owner.clone();
    let acl = security
        .acl
        .as_mut()
        .expect("sequence ACL was materialized");
    for grantee in grantees {
        let position = acl
            .iter()
            .position(|entry| entry.role == *grantee && acl_grantor(entry, &owner) == grantor)
            .unwrap_or_else(|| {
                acl.push(SequenceACLEntry {
                    role: grantee.clone(),
                    grantor: Some(grantor.to_string()),
                    privileges: SequencePrivileges::default(),
                    grant_options: SequencePrivileges::default(),
                });
                acl.len() - 1
            });
        let entry = &mut acl[position];
        entry.privileges.insert(privilege.mask());
        if grant_option && grantee.role_name().is_some_and(|name| name != owner) {
            entry.grant_options.insert(privilege.mask());
        }
    }
}

pub fn revoke_acl(
    security: &mut SequenceSecurity,
    privilege: ACLPrivilege,
    grantees: &[ACLGrantee],
    grantor: &str,
    grant_option_only: bool,
    cascade: bool,
) -> Result<(), SQLError> {
    let before = grant_option_roles(security, privilege);
    materialize_acl(security);
    let owner = security.role_owner.clone();
    let acl = security
        .acl
        .as_mut()
        .expect("sequence ACL was materialized");
    for entry in acl
        .iter_mut()
        .filter(|entry| grantees.contains(&entry.role) && acl_grantor(entry, &owner) == grantor)
    {
        entry.grant_options.remove(privilege.mask());
        if !grant_option_only {
            entry.privileges.remove(privilege.mask());
        }
    }
    remove_empty_entries(acl);
    revoke_dependent_acl(security, privilege, &before, cascade)
}

fn revoke_dependent_acl(
    security: &mut SequenceSecurity,
    privilege: ACLPrivilege,
    before: &BTreeSet<String>,
    cascade: bool,
) -> Result<(), SQLError> {
    loop {
        let current = grant_option_roles(security, privilege);
        let lost = before
            .difference(&current)
            .cloned()
            .collect::<BTreeSet<_>>();
        if lost.is_empty() {
            return Ok(());
        }
        let owner = security.role_owner.clone();
        let dependent = security.acl.as_ref().is_some_and(|acl| {
            acl.iter().any(|entry| {
                lost.contains(acl_grantor(entry, &owner))
                    && (entry.privileges.intersects(privilege.mask())
                        || entry.grant_options.intersects(privilege.mask()))
            })
        });
        if !dependent {
            return Ok(());
        }
        if !cascade {
            return Err(SQLError::Routine {
                sqlstate: "2BP01".into(),
                message: "dependent privileges exist".into(),
            });
        }
        let acl = security
            .acl
            .as_mut()
            .expect("dependent sequence privileges require an explicit ACL");
        for entry in acl
            .iter_mut()
            .filter(|entry| lost.contains(acl_grantor(entry, &owner)))
        {
            entry.privileges.remove(privilege.mask());
            entry.grant_options.remove(privilege.mask());
        }
        remove_empty_entries(acl);
    }
}

fn remove_empty_entries(acl: &mut Vec<SequenceACLEntry>) {
    acl.retain(|entry| !entry.privileges.is_empty() || !entry.grant_options.is_empty());
}

pub fn rewrite_acl_owner(security: &mut SequenceSecurity, new_owner: &str) {
    let old_owner = std::mem::replace(&mut security.role_owner, new_owner.to_string());
    let Some(acl) = security.acl.as_mut() else {
        return;
    };
    for entry in acl.iter_mut() {
        if entry.role.role_name() == Some(old_owner.as_str()) {
            entry.role = new_owner.into();
        }
        if entry.grantor.as_deref() == Some(&old_owner) {
            entry.grantor = Some(new_owner.to_string());
        }
    }
    let mut merged: Vec<SequenceACLEntry> = Vec::with_capacity(acl.len());
    for entry in std::mem::take(acl) {
        if let Some(existing) = merged.iter_mut().find(|existing| {
            existing.role == entry.role
                && acl_grantor(existing, new_owner) == acl_grantor(&entry, new_owner)
        }) {
            existing.privileges.insert(entry.privileges);
            existing.grant_options.insert(entry.grant_options);
        } else {
            merged.push(entry);
        }
    }
    *acl = merged;
}

pub fn role_can_view_sequence(
    security: &SequenceSecurity,
    subject: &(impl RoleSubject + ?Sized),
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
) -> bool {
    role_inherits(roles, memberships, subject, &security.role_owner)
        || role_has_any_sequence_privilege(security, subject, roles, memberships)
}

pub fn role_has_any_sequence_privilege(
    security: &SequenceSecurity,
    subject: &(impl RoleSubject + ?Sized),
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
) -> bool {
    [
        ACLPrivilege::Select,
        ACLPrivilege::Update,
        ACLPrivilege::Usage,
    ]
    .into_iter()
    .any(|privilege| {
        role_has_privilege(
            security,
            subject,
            PrivilegeCheck {
                privilege,
                grant_option: false,
            },
            roles,
            memberships,
        )
    })
}

pub fn role_can_select_sequence(
    security: &SequenceSecurity,
    subject: &(impl RoleSubject + ?Sized),
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
) -> bool {
    role_has_privilege(
        security,
        subject,
        PrivilegeCheck {
            privilege: ACLPrivilege::Select,
            grant_option: false,
        },
        roles,
        memberships,
    )
}

pub fn role_can_read_sequence_value(
    security: &SequenceSecurity,
    subject: &(impl RoleSubject + ?Sized),
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
) -> bool {
    [ACLPrivilege::Select, ACLPrivilege::Usage]
        .into_iter()
        .any(|privilege| {
            role_has_privilege(
                security,
                subject,
                PrivilegeCheck {
                    privilege,
                    grant_option: false,
                },
                roles,
                memberships,
            )
        })
}
