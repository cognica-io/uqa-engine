//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Grants on an object use one grantor and an independent delegation graph for each privilege.

use super::{
    acl_warning::acl_warning,
    object_acl::{self, ObjectACLDefault, UsageGrantRoles},
    rights::{ObjectRights, Privilege},
};
use crate::{
    ast::{GrantTableStmt, ObjectACLEntry, RoleAttribute, TableRevokeBehavior},
    catalog::roles::{
        identity::RoleSubject,
        memberships::{role_inherits_with_control, visit_reachable_roles},
        RoleDefinitions, RoleMembershipCatalog,
    },
    SQLError, SQLNotice,
};
use std::collections::{BTreeMap, BTreeSet};
use uqa_core::{
    catalog_role::{BoundACLEntry, RoleIdentity},
    memory::ProductionControl,
};

mod inquiry;
pub(super) use inquiry::InquiryArguments;

pub(super) struct ObjectGrants<'a, P> {
    pub owner: RoleIdentity,
    pub acl: Option<&'a [BoundACLEntry<P>]>,
    pub rights: ObjectRights,
}

impl<P: Copy + Into<ObjectRights>> ObjectGrants<'_, P> {
    pub(super) fn allows(
        &self,
        roles: &RoleDefinitions,
        memberships: &dyn RoleMembershipCatalog,
        subject: &(impl RoleSubject + ?Sized),
        right: Privilege,
        grant_option: bool,
        control: &ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        control.check()?;
        let superuser = subject
            .role_definition_with_control(roles, control)?
            .is_some_and(|role| role.has(RoleAttribute::Superuser));
        let grantees = self.acl.map(|entries| {
            entries
                .iter()
                .filter(move |entry| {
                    let rights = if grant_option {
                        entry.grant_options
                    } else {
                        entry.privileges
                    };
                    rights.into().contains(right)
                })
                .map(|entry| entry.role.as_ref())
        });
        ObjectACLDefault::OwnerOnly.try_allowed_grantees(
            &self.owner,
            grantees,
            grant_option,
            superuser,
            |role| role_inherits_with_control(roles, memberships, subject, role, control),
        )
    }

    fn best_grantor(
        &self,
        subjects: &UsageGrantRoles<'_>,
        requested: ObjectRights,
    ) -> Result<(RoleIdentity, ObjectRights), SQLError> {
        let current = subjects
            .current
            .role_definition(subjects.roles)
            .ok_or_else(|| SQLError::Internal("granting role is missing".into()))?;
        if current.has(RoleAttribute::Superuser) || current.identity() == self.owner {
            return Ok((self.owner, requested));
        }
        let mut best = (current.identity(), ObjectRights::default());
        visit_reachable_roles(
            subjects.memberships,
            current.identity(),
            |edge| edge.inherit_option,
            |role| {
                let available = if role == self.owner {
                    requested
                } else {
                    let mut available = ObjectRights::default();
                    for entry in self
                        .acl
                        .unwrap_or_default()
                        .iter()
                        .filter(|e| e.role == Some(role))
                    {
                        available.0 |= requested.0 & entry.grant_options.into().0;
                    }
                    available
                };
                if available.0.count_ones() > best.1 .0.count_ones() {
                    best = (role, available);
                }
                available == requested
            },
        );
        Ok(best)
    }
}

impl<P: Copy + Into<ObjectRights> + From<ObjectRights>> ObjectGrants<'_, P> {
    pub(super) fn change(
        &self,
        statement: &GrantTableStmt,
        requested: ObjectRights,
        subjects: &UsageGrantRoles<'_>,
        kind: &str,
        name: &str,
        notices: &mut Vec<SQLNotice>,
    ) -> Result<Vec<BoundACLEntry<P>>, SQLError> {
        let (grantor, available) = self.best_grantor(subjects, requested)?;
        if available.is_empty() {
            let mut permitted = false;
            for right in self.rights.iter() {
                if self.allows(
                    subjects.roles,
                    subjects.memberships,
                    &grantor,
                    right,
                    false,
                    &ProductionControl::uncontrolled(),
                )? {
                    permitted = true;
                    break;
                }
            }
            if !permitted {
                return Err(SQLError::Routine {
                    sqlstate: "42501".into(),
                    message: format!("permission denied for {kind} {name}"),
                });
            }
        }
        if available.is_empty() || (!statement.privileges.is_empty() && available != requested) {
            notices.push(acl_warning(statement.is_grant, !available.is_empty(), name));
        }
        let mut next = self.acl.map_or_else(
            || {
                vec![BoundACLEntry {
                    role: Some(self.owner),
                    grantor: self.owner,
                    privileges: self.rights.into(),
                    grant_options: ObjectRights::default().into(),
                }]
            },
            <[_]>::to_vec,
        );
        let mut grants: Vec<_> = available
            .iter()
            .map(|right| (right, Some(grant_paths(&next, right))))
            .collect();
        for &recipient in subjects.grantees {
            let option_recipient = if statement.is_grant && statement.grant_option {
                Some(object_acl::grant_option_recipient(recipient)?)
            } else {
                None
            };
            for (_, paths) in &mut grants {
                if statement.is_grant {
                    if let Some(grantee) = option_recipient {
                        object_acl::check_independent_grant_option(
                            self.owner,
                            paths.as_deref(),
                            grantee,
                            grantor,
                            subjects.roles,
                            subjects.memberships,
                        )?;
                    }
                    object_acl::grant(
                        self.owner,
                        paths,
                        recipient,
                        grantor,
                        statement.grant_option,
                    );
                } else {
                    object_acl::revoke_with_inheritance(
                        self.owner,
                        paths,
                        recipient,
                        grantor,
                        statement.grant_option_only,
                        statement.revoke_behavior == TableRevokeBehavior::Cascade,
                        |member, role| {
                            crate::catalog::roles::role_inherits(
                                subjects.roles,
                                subjects.memberships,
                                member,
                                role,
                            )
                        },
                    )?;
                }
            }
        }
        for (right, paths) in grants {
            merge_paths(&mut next, right, paths.as_deref().expect("explicit ACL"));
        }
        Ok(next)
    }
}

pub(super) fn remove_role_grants<P: Copy + Into<ObjectRights> + From<ObjectRights>>(
    owner: RoleIdentity,
    entries: &mut Vec<BoundACLEntry<P>>,
    rights: ObjectRights,
    roles: &BTreeSet<RoleIdentity>,
) -> Result<(), SQLError> {
    for right in rights.iter() {
        let mut paths = Some(grant_paths(entries, right));
        super::drop_owned::object(owner, &mut paths, roles)?;
        merge_paths(entries, right, paths.as_deref().expect("explicit ACL"));
    }
    Ok(())
}

fn grant_paths<P: Copy + Into<ObjectRights>>(
    entries: &[BoundACLEntry<P>],
    right: Privilege,
) -> Vec<ObjectACLEntry> {
    entries
        .iter()
        .filter(|entry| entry.privileges.into().contains(right))
        .map(|entry| ObjectACLEntry {
            role: entry.role,
            grantor: entry.grantor,
            grant_option: entry.grant_options.into().contains(right),
        })
        .collect()
}

/// Preserve the order of surviving ACL items and append new paths in grantee order.
fn merge_paths<P: Copy + Into<ObjectRights> + From<ObjectRights>>(
    entries: &mut Vec<BoundACLEntry<P>>,
    right: Privilege,
    paths: &[ObjectACLEntry],
) {
    let mut remaining: BTreeMap<_, _> = paths
        .iter()
        .map(|path| ((path.role, path.grantor), path.grant_option))
        .collect();
    entries.retain_mut(|entry| {
        let option = remaining.remove(&(entry.role, entry.grantor));
        let privileges = entry.privileges.into().with(right, option.is_some());
        entry.privileges = privileges.into();
        entry.grant_options = entry
            .grant_options
            .into()
            .with(right, option == Some(true))
            .into();
        !privileges.is_empty()
    });
    for path in paths {
        if let Some(option) = remaining.remove(&(path.role, path.grantor)) {
            entries.push(BoundACLEntry {
                role: path.role,
                grantor: path.grantor,
                privileges: ObjectRights::of(&[right]).into(),
                grant_options: ObjectRights::default().with(right, option).into(),
            });
        }
    }
}
