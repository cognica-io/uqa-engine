//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Change the defaults for one database and role in the issuing transaction.

pub mod persistence;
use super::{
    database_lifecycle::DatabaseSecurityRegistry, role_lifecycle::context::RoleExecutionContext,
    roles::locking::RoleLockContext,
};
use crate::row_locks::{shared_objects::SharedCatalogLock, RelationLockMode};
use uqa_sql::{
    ast::{AlterRoleSettingStmt, RoleAttribute, RoleSettingTarget, RoutineConfigAction},
    catalog::{
        dependencies::DATABASE_CLASS,
        roles::{
            definition::can_administer_role,
            identity::RoleSubject,
            memberships::role_is_superuser,
            resolve_role_specification, role_inherits,
            settings::{RoleSettingKey, RoleSettings},
            RoleIdentity,
        },
        DATABASE_NAME, DATABASE_OID,
    },
    semantics::parameters::setting::{remove_stored_value, set_stored_value},
    SQLError,
};
use uqa_storage::CatalogFacade;

pub trait RoleSettingsPublication {
    fn role_settings(&self) -> RoleSettings;
    fn settings_catalog(&self) -> Option<&dyn CatalogFacade>;
    fn publish_role_settings(&self, value: RoleSettings);
}

pub trait RoleSettingParameters {
    fn validate_role_parameter(&self, name: &str, value: Option<&str>) -> Result<String, SQLError>;
    fn show_role_parameter(&self, name: &str) -> Result<String, SQLError>;
}

pub struct RoleSettingsContext<'a> {
    pub roles: RoleExecutionContext<'a>,
    pub database: &'a dyn DatabaseSecurityRegistry,
    pub publication: &'a dyn RoleSettingsPublication,
    pub parameters: &'a dyn RoleSettingParameters,
}

pub type RoleSettingsWrite<'a> =
    Box<dyn FnOnce(&RoleSettingsContext<'_>) -> Result<(), SQLError> + 'a>;
pub trait RoleSettingsTransactions {
    fn with_role_settings_write(&self, write: RoleSettingsWrite<'_>) -> Result<(), SQLError>;
}

fn error(state: &str, message: String) -> SQLError {
    SQLError::Routine {
        sqlstate: state.into(),
        message,
    }
}

fn denied(object: &str, detail: String) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "42501".into(),
        message: format!("permission denied to alter {object}"),
        detail: Some(detail),
        hint: None,
    }
}

impl RoleSettingsContext<'_> {
    fn target(&self, target: &RoleSettingTarget) -> Result<RoleSettingKey, SQLError> {
        let (spec, database) = match target {
            RoleSettingTarget::Role { role, database } => (role.as_ref(), database.as_deref()),
            RoleSettingTarget::Database(name) => (None, Some(name.as_str())),
        };
        let analysis = &self.roles.analysis;
        let current = analysis.names.current_role();
        let locks = RoleLockContext {
            roles: analysis.roles,
            session: self.roles.locks,
        };
        let role = if let Some(spec) = spec {
            uqa_sql::catalog::roles::definition::require_alterable_role(spec)?;
            let target = resolve_role_specification(analysis.names, spec);
            let bound = locks.bind(&target)?;
            locks.lock(&bound, RelationLockMode::AccessShare)?;
            let roles = analysis.roles.role_definitions();
            let member = bound
                .role_definition(&roles)
                .ok_or_else(|| error("42704", format!("role \"{}\" does not exist", bound.name)))?;
            if member.has(RoleAttribute::Superuser) && !role_is_superuser(&roles, &current) {
                return Err(denied("role", "Only roles with the SUPERUSER attribute may alter roles with the SUPERUSER attribute.".into()));
            }
            if current
                .role_definition(&roles)
                .is_none_or(|r| r.identity() != member.identity())
                && !can_administer_role(analysis.roles, &roles, &current, &member.name)
            {
                return Err(denied("role", format!("Only roles with the CREATEROLE attribute and the ADMIN option on role \"{}\" may alter this role.", member.name)));
            }
            Some(member.identity())
        } else {
            None
        };
        let database = if let Some(name) = database {
            if name != DATABASE_NAME {
                return Err(error(
                    "3D000",
                    format!("database \"{name}\" does not exist"),
                ));
            }
            let oid = u32::try_from(DATABASE_OID).expect("database OID");
            let lock = self.roles.locks.acquire_shared_catalog(
                SharedCatalogLock::Object {
                    class_id: DATABASE_CLASS,
                    oid,
                },
                RelationLockMode::AccessShare,
            )?;
            self.roles.locks.refresh_shared_catalog()?;
            lock.retain();
            if role.is_none() {
                let roles = analysis.roles.role_definitions();
                let memberships = analysis.roles.role_memberships();
                let owner = self.database.security_read().role_owner;
                if !role_inherits(&roles, &memberships, &current, &owner) {
                    return Err(error("42501", format!("must be owner of database {name}")));
                }
            }
            oid
        } else {
            if role.is_none() && !role_is_superuser(&analysis.roles.role_definitions(), &current) {
                return Err(denied(
                    "setting",
                    "Only roles with the SUPERUSER attribute may alter settings globally.".into(),
                ));
            }
            0
        };
        Ok(RoleSettingKey { database, role })
    }

    pub fn alter(&self, statement: &AlterRoleSettingStmt) -> Result<(), SQLError> {
        let key = self.target(&statement.target)?;
        lock_setting(self.roles.locks, key, RelationLockMode::Exclusive)?.retain();
        self.roles.locks.refresh_shared_catalog()?;
        self.roles.publication.prepare_writer()?;
        let mut next = self.publication.role_settings();
        let previous = next.get(&key);
        let mut values = previous.cloned().unwrap_or_default();
        match &statement.action {
            RoutineConfigAction::Set { name, value } => {
                let name = self.parameters.validate_role_parameter(name, Some(value))?;
                set_stored_value(&mut values.0, name, value.clone());
            }
            RoutineConfigAction::FromCurrent { name } => {
                let value = self.parameters.show_role_parameter(name)?;
                let name = self
                    .parameters
                    .validate_role_parameter(name, Some(&value))?;
                set_stored_value(&mut values.0, name, value);
            }
            RoutineConfigAction::Reset { name } if previous.is_some() => {
                let name = self.parameters.validate_role_parameter(name, None)?;
                remove_stored_value(&mut values.0, &name);
            }
            RoutineConfigAction::ResetAll => {
                let superuser = role_is_superuser(
                    &self.roles.analysis.roles.role_definitions(),
                    &self.roles.analysis.names.current_role(),
                );
                if superuser {
                    values.0.clear();
                } else {
                    let mut protected = Vec::new();
                    for entry in values.0 {
                        match self.parameters.validate_role_parameter(&entry.0, None) {
                            Ok(_) => (),
                            Err(error)
                                if matches!(
                                    error.sqlstate(),
                                    Some("42501" | "55P02" | "42704" | "42602")
                                ) =>
                            {
                                protected.push(entry);
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    values.0 = protected;
                }
            }
            RoutineConfigAction::Reset { .. } => (),
        }
        if previous != Some(&values) && (previous.is_some() || !values.0.is_empty()) {
            if values.0.is_empty() {
                // Removing the last setting deletes the tuple, which also conflicts with FOR KEY SHARE.
                lock_setting(self.roles.locks, key, RelationLockMode::AccessExclusive)?.retain();
                next.remove(&key)?;
            } else {
                next.insert(key, values)?;
            }
            if let Some(catalog) = self.publication.settings_catalog() {
                persistence::write(catalog, key, next.get(&key))?;
            }
            self.publication.publish_role_settings(next);
        }
        Ok(())
    }
}

fn lock_setting(
    locks: &dyn crate::row_locks::shared_objects::SharedObjectLockSession,
    key: RoleSettingKey,
    mode: RelationLockMode,
) -> Result<crate::row_locks::ScopedRelationLock<'_>, SQLError> {
    let tuple = crate::row_locks::shared_objects::CatalogTupleKey::role_setting(
        key.database,
        u32::try_from(key.role.map_or(0, |role| role.oid))
            .map_err(|_| SQLError::Internal("invalid role OID in setting".into()))?,
    );
    locks.acquire_shared_catalog(tuple.lock(), mode)
}

pub fn drop_role(
    locks: &dyn crate::row_locks::shared_objects::SharedObjectLockSession,
    publication: &dyn RoleSettingsPublication,
    role: RoleIdentity,
) -> Result<(), SQLError> {
    let databases = [0, u32::try_from(DATABASE_OID).expect("database OID")];
    let keys = databases.map(|database| RoleSettingKey {
        database,
        role: Some(role),
    });
    let existing = publication.role_settings();
    if !keys.iter().any(|key| existing.get(key).is_some()) {
        return Ok(());
    }
    for &key in &keys {
        if existing.get(&key).is_some() {
            lock_setting(locks, key, RelationLockMode::AccessExclusive)?.retain();
        }
    }
    // Other roles can change while this deletion waits for a locked setting.
    locks.refresh_shared_catalog()?;
    let mut next = publication.role_settings();
    for key in keys {
        if next.remove(&key)? {
            if let Some(catalog) = publication.settings_catalog() {
                persistence::write(catalog, key, None)?;
            }
        }
    }
    publication.publish_role_settings(next);
    Ok(())
}
