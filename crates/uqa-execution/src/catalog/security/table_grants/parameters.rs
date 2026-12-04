//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind parameter names and their shared catalog tuples before publishing an ACL command.

use super::{prepared::resolve_roles, TableGrantContext};
use crate::{
    catalog::{
        identity::reserve_new_catalog_oid,
        security::{
            parameters::persist,
            roles::{
                dependencies::{prepare_role_dependencies, RoleDependencyCandidate},
                locking::RoleLockContext,
            },
        },
    },
    row_locks::{binding::acquire_relation, shared_objects::SharedCatalogLock, RelationLockMode},
};
use std::collections::BTreeSet;
use uqa_core::catalog_role::RoleIdentity;
use uqa_core::memory::{BudgetedMap, BudgetedVec, ProductionControl};
use uqa_sql::{
    ast::GrantTableStmt,
    catalog::{
        dependencies::PARAMETER_ACL_CLASS,
        roles::identity::RoleSubject,
        security::{
            acl_command::{validate_requested_grantor, AclCommandRoles},
            object_acl::{bind_grantees, UsageGrantRoles},
            parameters::ParameterGrants,
        },
        VirtualRelation,
    },
    semantics::parameters::catalog::parameter_key_with_control,
    SQLError,
};

impl TableGrantContext<'_> {
    fn lock_parameter_relation(&self) -> Result<(), SQLError> {
        acquire_relation(
            self.locks,
            &VirtualRelation::PgParameterACL.qualified_name(),
            RelationLockMode::RowExclusive,
            false,
        )?
        .retain();
        Ok(())
    }

    fn lock_parameter(
        &self,
        name: &str,
        create: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Option<u32>, SQLError> {
        let name_lock = self.shared_locks.acquire_shared_catalog(
            SharedCatalogLock::Name {
                class_id: PARAMETER_ACL_CLASS,
                name,
            },
            RelationLockMode::AccessExclusive,
        )?;
        self.shared_locks.refresh_shared_catalog()?;
        name_lock.retain();
        let existing_oid = self
            .parameters
            .parameter_grants()
            .get(name)
            .map(|row| row.oid);
        if let Some(oid) = existing_oid {
            let tuple = self.shared_locks.acquire_shared_catalog(
                SharedCatalogLock::Tuple {
                    class_id: PARAMETER_ACL_CLASS,
                    oid,
                },
                RelationLockMode::AccessExclusive,
            )?;
            self.shared_locks.refresh_shared_catalog()?;
            tuple.retain();
            return Ok(Some(oid));
        }
        if !create {
            return Ok(None);
        }
        self.parameters.check_parameter_grant_target(name)?;
        let oid = reserve_new_catalog_oid(
            self.shared_locks,
            PARAMETER_ACL_CLASS,
            "parameter ACL",
            |oid| {
                for row in self.parameters.parameter_grants().values() {
                    control.check()?;
                    if i64::from(row.oid) == oid {
                        return Ok(true);
                    }
                }
                Ok(false)
            },
        )?;
        Ok(Some(u32::try_from(oid).expect("reserved catalog OID")))
    }

    pub(super) fn grant_parameters(
        &self,
        statement: &GrantTableStmt,
        names: &[String],
    ) -> Result<(), SQLError> {
        if let Some(grantor) = &statement.grantor {
            validate_requested_grantor(self.names, &self.roles.role_definitions(), grantor)?;
        }
        self.lock_parameter_relation()?;
        let storage = self.parameters.parameter_grant_control()?;
        let control = ProductionControl::new(
            storage.memory(),
            storage.cancellation(),
            storage.cancellation(),
        );
        let mut targets = BudgetedVec::new(storage.memory());
        targets
            .reserve(names.len())
            .map_err(uqa_core::ValueRetentionError::from)?;
        for name in names {
            targets
                .push(parameter_key_with_control(name, &control)?)
                .map_err(uqa_core::ValueRetentionError::from)?;
        }
        let mut oids = BudgetedMap::new(storage.memory());
        for target in targets.iter() {
            control.check()?;
            let name = target.as_str();
            if !oids.contains_key(name) {
                let oid = self.lock_parameter(name, statement.is_grant, &control)?;
                oids.insert(name, oid)
                    .map_err(uqa_core::ValueRetentionError::from)?;
            }
        }
        let mut command_roles = AclCommandRoles::default();
        let role_locks = RoleLockContext {
            roles: self.roles,
            session: self.shared_locks,
        };
        let prepared = prepare_role_dependencies(
            &role_locks,
            || self.writer.prepare_writer(),
            || {
                let roles = self.roles.role_definitions();
                let resolved = resolve_roles(self, statement, &mut command_roles, &roles)?;
                let grantees = bind_grantees(&resolved.grantees, &roles)?;
                let rights = ParameterGrants::requested(statement)?;
                let memberships = self.roles.role_memberships();
                let subjects = UsageGrantRoles {
                    roles: &roles,
                    memberships: &memberships,
                    current: &resolved.current_user,
                    grantees: &grantees,
                };
                let registry = self.parameters.parameter_grants_write();
                let mut next = registry.clone();
                let mut notices = Vec::new();
                let mut dependencies = BTreeSet::new();
                for target in targets.iter() {
                    control.check()?;
                    let name = target.as_str();
                    let before = registry.get(name).map(|row| &row.acl[..]);
                    if let Some(warning) =
                        next.change_acl(name, statement, rights, &subjects, |_| {
                            oids.get(name).copied().flatten().ok_or_else(|| {
                                SQLError::Internal(
                                    "parameter ACL creation requires its reserved OID".into(),
                                )
                            })
                        })?
                    {
                        notices.push(warning);
                    }
                    let after = next.get(name).map(|row| &row.acl[..]);
                    let references = |acl| {
                        crate::catalog::security::referenced_acl_roles(
                            uqa_core::catalog_role::RoleIdentity::BOOTSTRAP,
                            acl,
                        )
                    };
                    for identity in references(after).difference(&references(before)) {
                        let role = identity.role_name(&roles).ok_or_else(|| {
                            SQLError::Internal("parameter ACL references a missing role".into())
                        })?;
                        dependencies.insert(role.to_owned());
                    }
                }
                Ok(RoleDependencyCandidate {
                    value: (registry, next, notices),
                    memberships,
                    roles,
                    dependencies,
                })
            },
        )?;
        let (registry, next, notices) = prepared.value;
        drop(prepared.memberships);
        drop(prepared.roles);
        self.publish_parameter_grants(registry, next, oids.iter().map(|(name, _)| *name))?;
        for notice in notices {
            self.notices.notice(notice);
        }
        Ok(())
    }

    pub(crate) fn remove_parameter_role_grants(
        &self,
        name: &str,
        oid: u32,
        roles: &BTreeSet<RoleIdentity>,
    ) -> Result<(), SQLError> {
        self.lock_parameter_relation()?;
        let storage = self.parameters.parameter_grant_control()?;
        let control = ProductionControl::new(
            storage.memory(),
            storage.cancellation(),
            storage.cancellation(),
        );
        if self.lock_parameter(name, false, &control)? != Some(oid) {
            return Ok(());
        }
        self.writer.prepare_writer()?;
        let registry = self.parameters.parameter_grants_write();
        let mut next = registry.clone();
        next.remove_role_grants(name, roles)?;
        self.publish_parameter_grants(registry, next, [name])
    }

    fn publish_parameter_grants<'a>(
        &self,
        mut registry: Box<dyn std::ops::DerefMut<Target = ParameterGrants> + '_>,
        next: ParameterGrants,
        targets: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), SQLError> {
        if registry.shares_roots(&next) {
            return Ok(());
        }
        if let Some(catalog) = self.catalog {
            for name in targets {
                if registry.get(name) != next.get(name) {
                    persist(catalog, name, next.get(name))?;
                }
            }
        }
        **registry = next;
        drop(registry);
        self.changes.catalog_registry_changed();
        Ok(())
    }
}
