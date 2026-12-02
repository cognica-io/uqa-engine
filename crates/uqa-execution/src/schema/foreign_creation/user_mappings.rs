//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Execute mapping DDL at the existing foreign catalog transaction boundary.

use super::ForeignCreationContext;
use crate::row_locks::{shared_objects::SharedCatalogLock, RelationLockMode};
use uqa_sql::{
    ast::{AclRoleSpecification, UserMappingAction, UserMappingStmt},
    catalog::{
        dependencies::{FOREIGN_SERVER_CLASS, USER_MAPPING_CLASS},
        foreign_server::ForeignServerDefinition,
        foreign_user_mapping::{UserMapping, UserMappingKey},
        roles::{
            identity::{RoleBinding, RoleSubject},
            resolve_role_specification, role_inherits,
        },
    },
    schema::foreign_servers::{missing_server, missing_server_notice, usage_allowed},
    SQLError, SQLNotice,
};

impl ForeignCreationContext<'_> {
    pub fn modify_user_mapping(&self, statement: &UserMappingStmt) -> Result<(), SQLError> {
        self.namespace
            .synchronize_catalog_registries()
            .map_err(storage_error)?;
        let skip_missing = matches!(
            statement.action,
            UserMappingAction::Drop { if_exists: true }
        );
        let role = match &statement.role {
            AclRoleSpecification::Public => None,
            AclRoleSpecification::Role(spec) => {
                let reference = resolve_role_specification(self.creation.names, spec);
                let roles = self.creation.roles.role_definitions();
                match reference.bind(&roles) {
                    Ok(role) => Some(role),
                    Err(error) if skip_missing && error.sqlstate() == Some("42704") => {
                        self.notices.push(SQLNotice::notice(format!(
                            "role \"{}\" does not exist, skipping",
                            reference.catalog_name(&roles)?
                        )));
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        let Some(server) = self.registry.servers().get(&statement.server).cloned() else {
            if skip_missing {
                self.notices.push(missing_server_notice(&statement.server));
                return Ok(());
            }
            return Err(missing_server(&statement.server));
        };
        let name = role.as_ref().map_or("public", |role| role.name.as_str());
        let key = UserMappingKey {
            server: (&server).into(),
            role: role.as_ref().map(RoleBinding::identity),
        };
        let previous = self.registry.user_mappings().get(&key).cloned();
        let next = match &statement.action {
            UserMappingAction::Create {
                options,
                if_not_exists,
            } => {
                self.require_mapping_authority(key, &server)?;
                if previous.is_some() {
                    let message = format!(
                        "user mapping for \"{name}\" already exists for server \"{}\"",
                        server.name
                    );
                    if *if_not_exists {
                        self.notices.push(
                            SQLNotice::notice(format!("{message}, skipping"))
                                .with_sqlstate("42710"),
                        );
                        return Ok(());
                    }
                    return Err(diagnostic("42710", message));
                }
                Some(self.new_user_mapping(options)?)
            }
            UserMappingAction::Alter { .. } | UserMappingAction::Drop { .. } => {
                let Some(original) = previous.as_ref() else {
                    let message = format!(
                        "user mapping for \"{name}\" does not exist for server \"{}\"",
                        server.name
                    );
                    if skip_missing {
                        self.notices
                            .push(SQLNotice::notice(format!("{message}, skipping")));
                        return Ok(());
                    }
                    return Err(diagnostic("42704", message));
                };
                self.require_mapping_authority(key, &server)?;
                if let UserMappingAction::Alter { options } = &statement.action {
                    Some(original.altered(options)?)
                } else {
                    None
                }
            }
        };
        if let Some(next) = &next {
            let validator = server
                .bound_wrapper(&self.registry.wrappers())?
                .validator
                .clone();
            if let Some(validator) = validator {
                self.invoke_foreign_validator(&validator, &next.options, USER_MAPPING_CLASS)?;
            }
        }
        if previous.is_none() {
            if let Some(role) = &role {
                self.creation.retain_owner(role)?;
            }
        }
        self.publish_user_mapping(key, previous.as_ref(), next)
    }

    fn new_user_mapping(&self, options: &[(String, String)]) -> Result<UserMapping, SQLError> {
        let oid = crate::catalog::identity::reserve_new_catalog_oid(
            self.creation.locks,
            USER_MAPPING_CLASS,
            "user mapping",
            |oid| {
                Ok(self
                    .registry
                    .user_mappings()
                    .values()
                    .any(|entry| i64::from(entry.oid) == oid))
            },
        )?;
        let oid = u32::try_from(oid).map_err(|error| SQLError::Internal(error.to_string()))?;
        let object_id = (self.allocate_identity)().map_err(storage_error)?;
        UserMapping::new(oid, object_id, options)
    }

    fn require_mapping_authority(
        &self,
        key: UserMappingKey,
        server: &ForeignServerDefinition,
    ) -> Result<(), SQLError> {
        let roles = self.creation.roles.role_definitions();
        let memberships = self.creation.roles.role_memberships();
        let current = self.creation.names.current_role();
        if role_inherits(&roles, &memberships, &current, &server.metadata.owner) {
            return Ok(());
        }
        if key.role.is_some_and(|mapped| {
            current
                .role_definition(&roles)
                .is_some_and(|role| role.identity() == mapped)
        }) {
            if usage_allowed(
                &server.metadata.owner,
                server.metadata.usage_acl.as_deref(),
                &current,
                &roles,
                &memberships,
            ) {
                return Ok(());
            }
            return Err(diagnostic(
                "42501",
                format!("permission denied for foreign server {}", server.name),
            ));
        }
        Err(diagnostic(
            "42501",
            format!("must be owner of foreign server {}", server.name),
        ))
    }

    fn publish_user_mapping(
        &self,
        key: UserMappingKey,
        previous: Option<&UserMapping>,
        next: Option<UserMapping>,
    ) -> Result<(), SQLError> {
        let role_oid = key.role.map_or(0, |role| role.oid).to_string();
        let target = previous.map_or(
            SharedCatalogLock::MemberName {
                class_id: USER_MAPPING_CLASS,
                owner_class_id: FOREIGN_SERVER_CLASS,
                owner_object_id: key.server.object_id,
                name: &role_oid,
            },
            |old| SharedCatalogLock::Tuple {
                class_id: USER_MAPPING_CLASS,
                oid: old.oid,
            },
        );
        let mode = if previous.is_some() && next.is_some() {
            RelationLockMode::Exclusive
        } else {
            RelationLockMode::AccessExclusive
        };
        let guard = self.creation.locks.acquire_shared_catalog(target, mode)?;
        self.creation
            .runtime
            .fence_catalog_writer_and_refresh_snapshot()?;
        self.creation.locks.refresh_shared_catalog()?;
        crate::catalog::foreign::user_mappings::publish(
            self.registry,
            self.catalog,
            self.changes,
            key,
            next,
            |current| check_current_mapping(key, previous, current),
        )?;
        guard.retain();
        Ok(())
    }
}

fn check_current_mapping(
    key: UserMappingKey,
    previous: Option<&UserMapping>,
    current: Option<&UserMapping>,
) -> Result<(), SQLError> {
    if let Some(original) = previous {
        let Some(current) = current.filter(|row| row.object_id == original.object_id) else {
            return Err(diagnostic("XX000", "tuple concurrently deleted".into()));
        };
        if current.revision != original.revision {
            return Err(diagnostic("XX000", "tuple concurrently updated".into()));
        }
    } else if current.is_some() {
        let role_oid = key.role.map_or(0, |role| role.oid);
        return Err(SQLError::Diagnostic {
            sqlstate: "23505".into(),
            message: r#"duplicate key value violates unique constraint "pg_user_mapping_user_server_index""#.into(),
            detail: Some(format!(
                "Key (umuser, umserver)=({role_oid}, {}) already exists.",
                key.server.oid
            )),
            hint: None,
        });
    }
    Ok(())
}

fn diagnostic(sqlstate: &str, message: String) -> SQLError {
    SQLError::Routine {
        sqlstate: sqlstate.into(),
        message,
    }
}

fn storage_error(error: uqa_storage::StorageBackendError) -> SQLError {
    uqa_sql::catalog::errors::storage_error("foreign user mapping", &error)
}
