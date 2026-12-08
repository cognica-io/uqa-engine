//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Check, grant and revoke the ACL of an object with one grantable privilege. The object kind determines its initial PUBLIC privilege. Owners always hold grant options.

use crate::ast::ObjectACLEntry;
use crate::catalog::roles::{identity::RoleSubject, role_inherits, RoleDefinition, RoleReference};
use crate::catalog::roles::{RoleDefinitions, RoleMembershipCatalog};
use crate::SQLError;
use std::collections::BTreeSet;
use uqa_core::{catalog_acl::ACLGrantee, catalog_role::RoleIdentity};

mod validation;
pub(crate) use validation::{collect_roles_from, validate_acl_from};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectACLDefault {
    OwnerOnly,
    PublicAndOwner,
}

impl ObjectACLDefault {
    pub fn allowed(
        self,
        owner: &RoleIdentity,
        acl: Option<&[ObjectACLEntry]>,
        grant_option: bool,
        superuser: bool,
        has_role: impl Fn(&RoleIdentity) -> bool,
    ) -> bool {
        self.try_allowed(owner, acl, grant_option, superuser, |role| {
            Ok::<_, std::convert::Infallible>(has_role(role))
        })
        .unwrap_or_else(|impossible| match impossible {})
    }

    /// Materialize the object's `PostgreSQL` default before its first GRANT or REVOKE.
    pub fn entries(self, owner: RoleIdentity) -> Vec<ObjectACLEntry> {
        let entry = |role| ObjectACLEntry {
            role,
            grantor: owner,
            grant_option: false,
        };
        match self {
            Self::OwnerOnly => vec![entry(Some(owner))],
            Self::PublicAndOwner => vec![entry(None), entry(Some(owner))],
        }
    }

    /// Check a possibly absent ACL with the same membership and grant-option rules as a stored ACL.
    pub fn try_allowed<E>(
        self,
        owner: &RoleIdentity,
        acl: Option<&[ObjectACLEntry]>,
        grant_option: bool,
        superuser: bool,
        has_role: impl FnMut(&RoleIdentity) -> Result<bool, E>,
    ) -> Result<bool, E> {
        let grantees = acl.map(|entries| {
            entries
                .iter()
                .filter(|entry| !grant_option || entry.grant_option)
                .map(|entry| entry.role.as_ref())
        });
        self.try_allowed_grantees(owner, grantees, grant_option, superuser, has_role)
    }

    /// Check the recipients of one requested privilege in an ACL with one or more privilege bits.
    pub(super) fn try_allowed_grantees<'a, E>(
        self,
        owner: &RoleIdentity,
        grantees: Option<impl Iterator<Item = Option<&'a RoleIdentity>>>,
        grant_option: bool,
        superuser: bool,
        mut has_role: impl FnMut(&RoleIdentity) -> Result<bool, E>,
    ) -> Result<bool, E> {
        if superuser || (grant_option && has_role(owner)?) {
            return Ok(true);
        }
        let Some(grantees) = grantees else {
            return match (grant_option, self) {
                (true, _) => Ok(false),
                (false, Self::PublicAndOwner) => Ok(true),
                (false, Self::OwnerOnly) => has_role(owner),
            };
        };
        for grantee in grantees {
            match grantee {
                None if !grant_option => return Ok(true),
                Some(role) if has_role(role)? => return Ok(true),
                _ => {}
            }
        }
        Ok(false)
    }
}

/// The object and its initial ACL determine how GRANT and REVOKE materialize a missing catalog value.
pub struct UsagePrivilegeObject<'a> {
    pub owner: RoleIdentity,
    pub acl: Option<&'a [ObjectACLEntry]>,
    pub default: ObjectACLDefault,
    pub kind: &'a str,
    pub name: &'a str,
}

pub struct UsageGrantRoles<'a> {
    pub roles: &'a RoleDefinitions,
    pub memberships: &'a dyn RoleMembershipCatalog,
    pub current: &'a RoleReference,
    pub grantees: &'a [Option<RoleIdentity>],
}

impl UsagePrivilegeObject<'_> {
    pub fn change<K>(
        &self,
        statement: &crate::ast::GrantTypeStmt<K>,
        usage: bool,
        subjects: &UsageGrantRoles<'_>,
        notices: &mut Vec<crate::SQLNotice>,
    ) -> Result<Vec<ObjectACLEntry>, SQLError> {
        let owner = self.owner;
        let grantor = select_grantor(
            owner,
            self.acl,
            subjects.current,
            subjects.roles,
            subjects.memberships,
        )
        .filter(|_| usage);
        let mut next = Some(
            self.acl
                .map_or_else(|| self.default.entries(owner), <[_]>::to_vec),
        );
        if grantor.is_none() {
            if !self.default.allowed(
                &owner,
                self.acl,
                false,
                crate::catalog::roles::memberships::role_is_superuser(
                    subjects.roles,
                    subjects.current,
                ),
                |role| role_inherits(subjects.roles, subjects.memberships, subjects.current, role),
            ) {
                return Err(SQLError::Routine {
                    sqlstate: "42501".into(),
                    message: format!("permission denied for {} {}", self.kind, self.name),
                });
            }
            notices.push(acl_warning(statement.is_grant, self.name));
        }
        for &grantee in subjects.grantees {
            if statement.is_grant && statement.grant_option {
                check_grant_option_recipient(
                    owner,
                    next.as_deref(),
                    grantee,
                    grantor,
                    subjects.roles,
                    subjects.memberships,
                )?;
            }
            if let Some(grantor) = grantor {
                if statement.is_grant {
                    grant(owner, &mut next, grantee, grantor, statement.grant_option);
                } else {
                    revoke(
                        owner,
                        &mut next,
                        grantee,
                        grantor,
                        statement.grant_option_only,
                        statement.revoke_behavior == crate::ast::TypeRevokeBehavior::Cascade,
                    )?;
                }
            }
        }
        Ok(next.expect("GRANT and REVOKE materialize the ACL"))
    }
}

fn invalid_grant(message: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "0LP01".into(),
        message: message.into(),
    }
}

pub(super) fn grant_option_recipient(
    grantee: Option<RoleIdentity>,
) -> Result<RoleIdentity, SQLError> {
    grantee.ok_or_else(|| invalid_grant("grant options can only be granted to roles"))
}

pub(super) fn check_grant_option_recipient(
    owner: RoleIdentity,
    acl: Option<&[ObjectACLEntry]>,
    grantee: Option<RoleIdentity>,
    grantor: Option<RoleIdentity>,
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
) -> Result<(), SQLError> {
    let recipient = grant_option_recipient(grantee)?;
    if let Some(grantor) = grantor {
        check_independent_grant_option(owner, acl, recipient, grantor, roles, memberships)?;
    }
    Ok(())
}

/// Exclude the recipient's grant options and everything delegated solely through them before checking the grantor.
pub(super) fn check_independent_grant_option(
    owner: RoleIdentity,
    acl: Option<&[ObjectACLEntry]>,
    recipient: RoleIdentity,
    grantor: RoleIdentity,
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
) -> Result<(), SQLError> {
    if grantor == owner {
        return Ok(());
    }
    let inherits = |member: &RoleIdentity, role: &RoleIdentity| {
        role_inherits(roles, memberships, member, role)
    };
    let mut independent = acl.map(<[_]>::to_vec);
    while let Some(source) = independent.iter().flatten().find_map(|entry| {
        (entry.role == Some(recipient) && entry.grant_option).then_some(entry.grantor)
    }) {
        revoke_with_inheritance(
            owner,
            &mut independent,
            Some(recipient),
            source,
            false,
            true,
            inherits,
        )?;
    }
    if !ObjectACLDefault::OwnerOnly.allowed(&owner, independent.as_deref(), true, false, |role| {
        inherits(&grantor, role)
    }) {
        return Err(invalid_grant(
            "grant options cannot be granted back to your own grantor",
        ));
    }
    Ok(())
}

/// Whether a role holding `has_role` memberships may use the object, or grant it when `grant_option` is set.
pub fn privilege_allowed(
    owner: &RoleIdentity,
    acl: Option<&[ObjectACLEntry]>,
    grant_option: bool,
    superuser: bool,
    has_role: impl Fn(&RoleIdentity) -> bool,
) -> bool {
    ObjectACLDefault::PublicAndOwner.allowed(owner, acl, grant_option, superuser, has_role)
}

/// Observe the same ordered ACL through a fallible membership resolver, preserving its first error and short-circuiting permitted entries.
pub fn try_privilege_allowed<E>(
    owner: &RoleIdentity,
    acl: Option<&[ObjectACLEntry]>,
    grant_option: bool,
    superuser: bool,
    has_role: impl FnMut(&RoleIdentity) -> Result<bool, E>,
) -> Result<bool, E> {
    ObjectACLDefault::PublicAndOwner.try_allowed(owner, acl, grant_option, superuser, has_role)
}

/// Roles whose grant option is reachable from the owner through grant-option entries.
pub fn grant_option_roles(
    owner: RoleIdentity,
    acl: Option<&[ObjectACLEntry]>,
) -> BTreeSet<RoleIdentity> {
    let mut reachable = BTreeSet::from([owner]);
    crate::catalog::work::inline(validation::extend_from(
        acl,
        &mut reachable,
        &uqa_core::memory::ProductionControl::uncontrolled(),
        &mut (),
    ))
    .expect("ordinary grant closure has no fallible admission or work channel");
    reachable
}

/// `select_best_grantor`: the owner when the current user inherits it, then the current user's own grant option, then an inherited role's grant option. `None` means the command grants or revokes nothing and warns.
pub fn select_grantor(
    owner: RoleIdentity,
    acl: Option<&[ObjectACLEntry]>,
    current_user: &(impl RoleSubject + ?Sized),
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
) -> Option<RoleIdentity> {
    if role_inherits(roles, memberships, current_user, &owner) {
        return Some(owner);
    }
    let grant_options = grant_option_roles(owner, acl);
    if let Some(identity) = current_user
        .role_definition(roles)
        .map(RoleDefinition::identity)
        .filter(|identity| grant_options.contains(identity))
    {
        return Some(identity);
    }
    acl.and_then(|acl| {
        acl.iter()
            .filter_map(|entry| entry.role)
            .filter(|role| grant_options.contains(role))
            .find(|role| role_inherits(roles, memberships, current_user, role))
    })
}

fn materialize(
    owner: RoleIdentity,
    acl: &mut Option<Vec<ObjectACLEntry>>,
) -> &mut Vec<ObjectACLEntry> {
    acl.get_or_insert_with(|| ObjectACLDefault::PublicAndOwner.entries(owner))
}

/// The ACL a GRANT or REVOKE stores: `ExecGrant_common` substitutes the default ACL for a missing one and always writes its result, so the default becomes explicit even when the command changes nothing.
#[must_use]
pub fn explicit_acl(
    owner: RoleIdentity,
    mut acl: Option<Vec<ObjectACLEntry>>,
) -> Option<Vec<ObjectACLEntry>> {
    materialize(owner, &mut acl);
    acl
}

/// Add the privilege, merging the grant option into an existing entry from the same grantor.
pub fn grant(
    owner: RoleIdentity,
    acl: &mut Option<Vec<ObjectACLEntry>>,
    grantee: Option<RoleIdentity>,
    grantor: RoleIdentity,
    grant_option: bool,
) {
    let entries = materialize(owner, acl);
    if let Some(entry) = entries
        .iter_mut()
        .find(|entry| entry.role == grantee && entry.grantor == grantor)
    {
        entry.grant_option |= grant_option;
    } else {
        entries.push(ObjectACLEntry {
            role: grantee,
            grantor,
            grant_option,
        });
    }
}

/// Remove the privilege or only its grant option; revoking what the grantor did not grant changes nothing, and `ExecGrant_*` warns only when the grantor holds no grant option. Privileges granted through a lost grant option require CASCADE.
pub fn revoke(
    owner: RoleIdentity,
    acl: &mut Option<Vec<ObjectACLEntry>>,
    grantee: Option<RoleIdentity>,
    grantor: RoleIdentity,
    grant_option_only: bool,
    cascade: bool,
) -> Result<(), SQLError> {
    revoke_with_inheritance(
        owner,
        acl,
        grantee,
        grantor,
        grant_option_only,
        cascade,
        PartialEq::eq,
    )
}

/// Cascade only from a grantee that has just lost its last applicable grant option.
pub(super) fn revoke_with_inheritance(
    owner: RoleIdentity,
    acl: &mut Option<Vec<ObjectACLEntry>>,
    grantee: Option<RoleIdentity>,
    grantor: RoleIdentity,
    grant_option_only: bool,
    cascade: bool,
    inherits: impl Fn(&RoleIdentity, &RoleIdentity) -> bool,
) -> Result<(), SQLError> {
    let entries = materialize(owner, acl);
    let Some(position) = entries
        .iter()
        .position(|entry| entry.role == grantee && entry.grantor == grantor)
    else {
        return Ok(());
    };
    let original = entries[position].clone();
    if grant_option_only {
        entries[position].grant_option = false;
    } else {
        entries.remove(position);
    }
    let Some(grantee) = grantee.filter(|_| original.grant_option) else {
        return Ok(());
    };
    let mut pending = vec![grantee];
    while let Some(lost) = pending.pop() {
        if ObjectACLDefault::OwnerOnly.allowed(&owner, Some(entries), true, false, |role| {
            inherits(&lost, role)
        }) {
            continue;
        }
        if !cascade {
            if entries.iter().any(|entry| entry.grantor == lost) {
                if grant_option_only {
                    entries[position] = original;
                } else {
                    entries.insert(position, original);
                }
                return Err(SQLError::Diagnostic {
                    sqlstate: "2BP01".into(),
                    message: "dependent privileges exist".into(),
                    detail: None,
                    hint: Some("Use CASCADE to revoke them too.".into()),
                });
            }
            return Ok(());
        }
        entries.retain(|entry| {
            if entry.grantor != lost {
                return true;
            }
            if let Some(next) = entry.role.filter(|_| entry.grant_option) {
                pending.push(next);
            }
            false
        });
    }
    Ok(())
}

/// `aclnewowner`: the new owner replaces the old one as grantee and grantor, and entries that become identical merge.
pub fn rewrite_owner(
    acl: &mut Option<Vec<ObjectACLEntry>>,
    old_owner: RoleIdentity,
    new_owner: RoleIdentity,
) {
    rewrite_owner_paths(
        acl,
        old_owner,
        new_owner,
        |entry| (&mut entry.role, &mut entry.grantor),
        |kept, additional| kept.grant_option |= additional.grant_option,
    );
}

pub fn rewrite_bound_acl_owner<P>(
    acl: &mut Option<Vec<uqa_core::catalog_role::BoundACLEntry<P>>>,
    old_owner: RoleIdentity,
    new_owner: RoleIdentity,
    union: impl Fn(&mut P, P),
) {
    rewrite_owner_paths(
        acl,
        old_owner,
        new_owner,
        |entry| (&mut entry.role, &mut entry.grantor),
        |kept, additional| {
            union(&mut kept.privileges, additional.privileges);
            union(&mut kept.grant_options, additional.grant_options);
        },
    );
}

fn rewrite_owner_paths<T>(
    acl: &mut Option<Vec<T>>,
    old_owner: RoleIdentity,
    new_owner: RoleIdentity,
    endpoints: impl Fn(&mut T) -> (&mut Option<RoleIdentity>, &mut RoleIdentity),
    merge: impl Fn(&mut T, T),
) {
    let Some(entries) = acl else { return };
    let mut positions = std::collections::BTreeMap::new();
    let mut retained = Vec::with_capacity(entries.len());
    for mut entry in std::mem::take(entries) {
        let (role, grantor) = endpoints(&mut entry);
        if *role == Some(old_owner) {
            *role = Some(new_owner);
        }
        if *grantor == old_owner {
            *grantor = new_owner;
        }
        let key = (*role, *grantor);
        match positions.entry(key) {
            std::collections::btree_map::Entry::Occupied(position) => {
                merge(&mut retained[*position.get()], entry);
            }
            std::collections::btree_map::Entry::Vacant(position) => {
                position.insert(retained.len());
                retained.push(entry);
            }
        }
    }
    *entries = retained;
}

/// Validate the role identities and grant paths of an ACL: every endpoint names a role incarnation, PUBLIC holds no grant option, no grant path repeats, and every grantor's grant option is reachable from the owner.
pub fn validate_acl(
    owner: RoleIdentity,
    acl: Option<&[ObjectACLEntry]>,
    object_kind: &str,
) -> Result<(), SQLError> {
    crate::catalog::work::inline(validation::validate_with(
        owner,
        acl,
        object_kind,
        (BTreeSet::new(), BTreeSet::new()),
        &uqa_core::memory::ProductionControl::uncontrolled(),
        &mut (),
    ))
}

/// The owner and every role named by the ACL.
pub fn acl_roles(owner: RoleIdentity, acl: Option<&[ObjectACLEntry]>) -> BTreeSet<RoleIdentity> {
    let mut identities = BTreeSet::new();
    crate::catalog::work::inline(collect_roles_from(
        owner,
        acl,
        &mut identities,
        &uqa_core::memory::ProductionControl::uncontrolled(),
        &mut (),
    ))
    .expect("ordinary role collection has no fallible admission or work channel");
    identities
}

/// Record the names of roles that an ACL change newly references, excluding the owners.
pub fn added_acl_roles(
    before: (RoleIdentity, Option<&[ObjectACLEntry]>),
    after: (RoleIdentity, Option<&[ObjectACLEntry]>),
    roles: &RoleDefinitions,
    object_kind: &str,
    added: &mut BTreeSet<String>,
) -> Result<(), SQLError> {
    let mut old = acl_roles(before.0, before.1);
    old.remove(&before.0);
    let mut new = acl_roles(after.0, after.1);
    new.remove(&after.0);
    validate_acl(after.0, after.1, object_kind)?;
    for identity in new.difference(&old) {
        added.insert(
            identity
                .role_name(roles)
                .ok_or_else(|| {
                    SQLError::Internal(format!(
                        "invalid {object_kind} authority: missing ACL incarnation"
                    ))
                })?
                .to_owned(),
        );
    }
    Ok(())
}

/// Bind grantee names to role incarnations; PUBLIC stays unbound.
pub fn bind_grantees(
    grantees: &[ACLGrantee],
    roles: &RoleDefinitions,
) -> Result<Vec<Option<RoleIdentity>>, SQLError> {
    grantees
        .iter()
        .map(|grantee| {
            grantee
                .role_name()
                .map(|name| {
                    RoleReference::from(name)
                        .bind(roles)
                        .map(|role| role.identity())
                })
                .transpose()
        })
        .collect()
}

/// The WARNING of a GRANT or REVOKE whose current user holds no grant option, naming the object without its schema.
pub fn acl_warning(is_grant: bool, local_name: &str) -> crate::SQLNotice {
    super::acl_warning::acl_warning(is_grant, false, local_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(value: u8) -> RoleIdentity {
        RoleIdentity {
            oid: i64::from(value),
            object_id: [value; 16],
        }
    }

    fn grant_entry(grantee: u8, grantor: u8) -> ObjectACLEntry {
        ObjectACLEntry {
            role: Some(role(grantee)),
            grantor: role(grantor),
            grant_option: true,
        }
    }

    #[test]
    fn grant_option_reachability_requires_an_owner_root() {
        let disconnected_cycle = [grant_entry(2, 3), grant_entry(3, 2)];
        assert_eq!(
            grant_option_roles(role(1), Some(&disconnected_cycle)),
            BTreeSet::from([role(1)])
        );
        let rooted_cycle = [grant_entry(2, 1), grant_entry(3, 2), grant_entry(2, 3)];
        assert_eq!(
            grant_option_roles(role(1), Some(&rooted_cycle)),
            BTreeSet::from([role(1), role(2), role(3)])
        );
    }

    #[test]
    fn grant_option_reachability_accepts_an_independent_owner_path() {
        let acl = [
            grant_entry(2, 1),
            grant_entry(3, 2),
            grant_entry(3, 1),
            grant_entry(4, 3),
        ];
        assert_eq!(
            grant_option_roles(role(1), Some(&acl[2..])),
            BTreeSet::from([role(1), role(3), role(4)])
        );
    }

    #[test]
    fn revoking_a_grant_option_with_dependent_grants_requires_cascade() {
        let owner = role(1);
        let mut acl = None;
        grant(owner, &mut acl, Some(role(2)), owner, true);
        grant(owner, &mut acl, Some(role(3)), role(2), false);
        let error = revoke(owner, &mut acl.clone(), Some(role(2)), owner, true, false).unwrap_err();
        assert_eq!(error.sqlstate(), Some("2BP01"));
        assert_eq!(error.hint(), Some("Use CASCADE to revoke them too."));
        revoke(owner, &mut acl, Some(role(2)), owner, true, true).unwrap();
        assert_eq!(
            acl.unwrap(),
            [
                ObjectACLEntry {
                    role: None,
                    grantor: owner,
                    grant_option: false
                },
                ObjectACLEntry {
                    role: Some(owner),
                    grantor: owner,
                    grant_option: false
                },
                ObjectACLEntry {
                    role: Some(role(2)),
                    grantor: owner,
                    grant_option: false
                },
            ]
        );
    }
}
