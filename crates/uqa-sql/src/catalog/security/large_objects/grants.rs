//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SELECT and UPDATE share one grantor and retain a separate grant-option path for each right.

use super::{LargeObjectMetadata, LargeObjectPrivilege, LargeObjectPrivileges};
use crate::{
    ast::{DefaultAclObject, GrantTableStmt, ObjectAclEntry, RoleAttribute, TableRevokeBehavior},
    catalog::{
        roles::{
            identity::RoleSubject, memberships::visit_reachable_roles, RoleDefinitions,
            RoleMemberships,
        },
        security::{acl_warning::acl_warning, object_acl},
    },
    SQLError, SQLNotice,
};
use std::collections::BTreeMap;
use uqa_core::{
    catalog_role::{BoundAclEntry, RoleIdentity},
    memory::ProductionControl,
};

impl LargeObjectPrivileges {
    const ALL: Self = Self {
        select: true,
        update: true,
    };

    pub fn requested(statement: &GrantTableStmt) -> Result<Self, SQLError> {
        if statement
            .privileges
            .iter()
            .any(|spec| !spec.columns.is_empty())
        {
            return Err(SQLError::Routine {
                sqlstate: "0LP01".into(),
                message: "column privileges are only valid for relations".into(),
            });
        }
        Ok(DefaultAclObject::LargeObject
            .requested(&statement.privileges)?
            .large_object())
    }
}

impl LargeObjectPrivilege {
    fn paths(self, next: &[Entry]) -> Vec<ObjectAclEntry> {
        next.iter()
            .filter(|entry| self.granted_by(entry.privileges))
            .map(|entry| ObjectAclEntry {
                role: entry.role,
                grantor: entry.grantor,
                grant_option: self.granted_by(entry.grant_options),
            })
            .collect::<Vec<_>>()
    }
}

type Entry = BoundAclEntry<LargeObjectPrivileges>;

impl LargeObjectMetadata {
    pub fn remove_role_grants(
        &mut self,
        roles: &std::collections::BTreeSet<RoleIdentity>,
    ) -> Result<(), SQLError> {
        if let Some(entries) = &mut self.acl {
            for right in [LargeObjectPrivilege::Select, LargeObjectPrivilege::Update] {
                let mut paths = Some(right.paths(entries));
                crate::catalog::security::drop_owned::object(self.owner, &mut paths, roles)?;
                merge_paths(
                    entries,
                    right,
                    paths.as_deref().expect("explicit large object ACL"),
                );
            }
        }
        Ok(())
    }

    fn best_grantor(
        &self,
        current: &impl RoleSubject,
        roles: &RoleDefinitions,
        memberships: &RoleMemberships,
        requested: LargeObjectPrivileges,
    ) -> Result<(RoleIdentity, LargeObjectPrivileges), SQLError> {
        let current = current
            .role_definition(roles)
            .ok_or_else(|| SQLError::Internal("large object grantor is missing".into()))?;
        if current.has(RoleAttribute::Superuser) || current.identity() == self.owner {
            return Ok((self.owner, requested));
        }
        let mut best = (current.identity(), LargeObjectPrivileges::default());
        visit_reachable_roles(
            memberships,
            current.identity(),
            |edge| edge.inherit_option,
            |role| {
                let mut rights = LargeObjectPrivileges::default();
                if role == self.owner {
                    rights = requested;
                } else if let Some(entries) = &self.acl {
                    for entry in entries.iter().filter(|entry| entry.role == Some(role)) {
                        rights.select |= requested.select && entry.grant_options.select;
                        rights.update |= requested.update && entry.grant_options.update;
                    }
                }
                if rights.mask().count_ones() > best.1.mask().count_ones() {
                    best = (role, rights);
                }
                rights == requested
            },
        );
        Ok(best)
    }

    pub fn change_acl(
        &mut self,
        oid: u32,
        statement: &GrantTableStmt,
        requested: LargeObjectPrivileges,
        subjects: &object_acl::UsageGrantRoles<'_>,
    ) -> Result<Option<SQLNotice>, SQLError> {
        let roles = subjects.roles;
        let memberships = subjects.memberships;
        let (grantor, available) =
            self.best_grantor(subjects.current, roles, memberships, requested)?;
        let name = format!("large object {oid}");
        let none = available.mask() == 0;
        if none {
            let permitted = |right| {
                self.allows(
                    roles,
                    memberships,
                    &grantor,
                    right,
                    false,
                    &ProductionControl::uncontrolled(),
                )
            };
            if !permitted(LargeObjectPrivilege::Select)?
                && !permitted(LargeObjectPrivilege::Update)?
            {
                return Err(SQLError::Routine {
                    sqlstate: "42501".into(),
                    message: format!("permission denied for large object {name}"),
                });
            }
        }
        let warning = (none || (!statement.privileges.is_empty() && available != requested))
            .then(|| acl_warning(statement.is_grant, !none, &name));
        let mut next = self.acl.clone().unwrap_or_else(|| {
            vec![Entry {
                role: Some(self.owner),
                grantor: self.owner,
                privileges: LargeObjectPrivileges::ALL,
                grant_options: LargeObjectPrivileges::default(),
            }]
        });
        for right in [LargeObjectPrivilege::Select, LargeObjectPrivilege::Update] {
            if !right.granted_by(available) {
                continue;
            }
            let mut paths = Some(right.paths(&next));
            for &recipient in subjects.grantees {
                if statement.is_grant {
                    if statement.grant_option {
                        object_acl::check_grant_option_recipient(
                            self.owner,
                            paths.as_deref(),
                            recipient,
                            Some(grantor),
                            roles,
                            memberships,
                        )?;
                    }
                    object_acl::grant(
                        self.owner,
                        &mut paths,
                        recipient,
                        grantor,
                        statement.grant_option,
                    );
                } else {
                    object_acl::revoke(
                        self.owner,
                        &mut paths,
                        recipient,
                        grantor,
                        statement.grant_option_only,
                        statement.revoke_behavior == TableRevokeBehavior::Cascade,
                    )?;
                }
            }
            merge_paths(
                &mut next,
                right,
                paths.as_deref().expect("explicit large object ACL"),
            );
        }
        self.acl = Some(next);
        Ok(warning)
    }
}

/// Preserve the order of surviving aclitems and append new paths in grantee order.
fn merge_paths(entries: &mut Vec<Entry>, right: LargeObjectPrivilege, paths: &[ObjectAclEntry]) {
    let mut remaining: BTreeMap<_, _> = paths
        .iter()
        .map(|path| ((path.role, path.grantor), path.grant_option))
        .collect();
    entries.retain_mut(|entry| {
        let option = remaining.remove(&(entry.role, entry.grantor));
        right.set(&mut entry.privileges, option.is_some());
        right.set(&mut entry.grant_options, option == Some(true));
        entry.privileges.mask() != 0
    });
    for path in paths {
        if let Some(option) = remaining.remove(&(path.role, path.grantor)) {
            let mut privileges = LargeObjectPrivileges::default();
            let mut grant_options = LargeObjectPrivileges::default();
            right.set(&mut privileges, true);
            right.set(&mut grant_options, option);
            entries.push(Entry {
                role: path.role,
                grantor: path.grantor,
                privileges,
                grant_options,
            });
        }
    }
}
