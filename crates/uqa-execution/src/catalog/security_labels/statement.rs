//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve and lock the object before invoking its session's label provider.

use super::{set, SecurityLabelCheck, SecurityLabelProviders, SecurityLabelPublication};
use crate::{
    catalog::context::CatalogContext,
    row_locks::{
        binding::{bind_relation, RelationBinding, RelationDefinitionSession},
        shared_objects::{CatalogTupleKey, SharedCatalogLock, SharedObjectLockSession},
        RelationLockMode,
    },
};
use parking_lot::RwLock;
use uqa_sql::{
    ast::{RelationPersistence, RoleAttribute, SecurityLabelStmt, SecurityLabelTarget},
    catalog::{
        dependencies::{ObjectAddress, ROLE_CLASS},
        roles::{identity::RoleSubject, memberships::role_has_transitive_admin, role_inherits},
        security::ownership::require_relation_ownership,
        security_labels::SecurityLabelKey,
    },
    routines::{declaration::RoutineTypeCatalog, lifecycle::names::RoutineNameCatalog},
    SQLError,
};

mod targets;

pub struct SecurityLabelContext<'a> {
    pub catalog: CatalogContext<'a>,
    pub providers: &'a RwLock<SecurityLabelProviders>,
    pub relations: &'a dyn RelationDefinitionSession,
    pub shared: &'a dyn SharedObjectLockSession,
    pub names: &'a dyn RoutineNameCatalog,
    pub types: &'a dyn RoutineTypeCatalog,
    pub publication: &'a dyn SecurityLabelPublication,
}

pub type SecurityLabelWrite<'a> =
    Box<dyn FnOnce(&SecurityLabelContext<'_>) -> Result<(), SQLError> + 'a>;
pub trait SecurityLabelTransactions {
    fn with_security_label_write(&self, write: SecurityLabelWrite<'_>) -> Result<(), SQLError>;
}

struct LabelObject {
    address: ObjectAddress,
    name: String,
    kind: &'static str,
    owner: i64,
    persistence: RelationPersistence,
    incarnation: Option<[u8; 16]>,
    unsupported_column_kind: Option<&'static str>,
}

impl LabelObject {
    fn new(
        class: u32,
        oid: i64,
        kind: &'static str,
        name: &str,
        owner: i64,
    ) -> Result<Self, SQLError> {
        let oid = u32::try_from(oid).map_err(|err| SQLError::Internal(err.to_string()))?;
        Ok(Self {
            address: ObjectAddress::whole(class, oid),
            name: name.into(),
            kind,
            owner,
            persistence: RelationPersistence::Permanent,
            incarnation: None,
            unsupported_column_kind: None,
        })
    }
}

impl SecurityLabelContext<'_> {
    pub fn apply(&self, statement: &SecurityLabelStmt) -> Result<(), SQLError> {
        let (provider, callback) = self
            .providers
            .read()
            .resolve(statement.provider.as_deref())?;
        let object = self.lock_target(&statement.target)?;
        let catalog = self.catalog.catalog_read_view();
        let definitions = &catalog.snapshot().definitions;
        let current = self.catalog.current_role();
        let role = current
            .role_definition(&definitions.roles)
            .ok_or_else(|| error("42501", "permission denied"))?;
        let superuser = role.has(RoleAttribute::Superuser);
        if !superuser {
            if object.address.class_id == ROLE_CLASS {
                let target = definitions.roles.get(&object.name).ok_or_else(|| {
                    error("42704", format!("role \"{}\" does not exist", object.name))
                })?;
                let detail = if target.has(RoleAttribute::Superuser) {
                    Some("The current user must have the SUPERUSER attribute.".to_owned())
                } else if !role.has(RoleAttribute::CreateRole) {
                    Some("The current user must have the CREATEROLE attribute.".to_owned())
                } else if !role_has_transitive_admin(
                    &definitions.role_memberships,
                    role.identity(),
                    target.identity(),
                ) {
                    Some(format!(
                        "The current user must have the ADMIN option on role \"{}\".",
                        target.name
                    ))
                } else {
                    None
                };
                if let Some(detail) = detail {
                    return Err(SQLError::Diagnostic {
                        sqlstate: "42501".into(),
                        message: "permission denied".into(),
                        detail: Some(detail),
                        hint: None,
                    });
                }
            } else {
                let owned = definitions
                    .roles
                    .values()
                    .find(|owner| owner.oid == object.owner)
                    .is_some_and(|owner| {
                        role_inherits(
                            &definitions.roles,
                            &definitions.role_memberships,
                            &current,
                            &owner.identity(),
                        )
                    });
                require_relation_ownership(&object.name, object.kind, owned)?;
            }
        }
        if let Some(kind) = object.unsupported_column_kind {
            return Err(SQLError::Diagnostic {
                sqlstate: "42809".into(),
                message: format!("cannot set security label on relation \"{}\"", object.name),
                detail: uqa_sql::catalog::analysis::relkind_not_supported_detail(kind),
                hint: None,
            });
        }
        callback(SecurityLabelCheck {
            object: object.address,
            role: &role.name,
            superuser,
            label: statement.label.as_deref(),
        })?;
        let key = SecurityLabelKey {
            object: object.address,
            provider,
        };
        let tuple =
            CatalogTupleKey::security_label(key.catalog_relation(), key.object, &key.provider);
        let mode = if statement.label.is_some() {
            RelationLockMode::Exclusive
        } else {
            RelationLockMode::AccessExclusive
        };
        self.shared
            .acquire_shared_catalog(tuple.lock(), mode)?
            .retain();
        self.shared.refresh_shared_catalog()?;
        self.relations.prepare_definition_write()?;
        set(
            self.publication,
            key,
            statement.label.as_deref(),
            object.persistence,
        )
    }

    fn lock_target(&self, target: &SecurityLabelTarget) -> Result<LabelObject, SQLError> {
        if let Some((name, kind, column)) = targets::relation_spec(target) {
            let binding = bind_relation(
                self.relations,
                RelationLockMode::ShareUpdateExclusive,
                false,
                || {
                    let (object, canonical) = targets::relation(&self.catalog, name, kind, column)?;
                    Ok(Some(RelationBinding {
                        name: canonical,
                        object_id: object.incarnation,
                        value: object,
                    }))
                },
                |_| Ok(()),
            )?;
            return binding
                .map(|binding| binding.value)
                .ok_or_else(|| error("42P01", format!("relation \"{name}\" does not exist")));
        }
        loop {
            let first = targets::object(self, target)?;
            let guard = self.shared.acquire_shared_catalog(
                SharedCatalogLock::Object {
                    class_id: first.address.class_id,
                    oid: first.address.object_id,
                },
                RelationLockMode::ShareUpdateExclusive,
            )?;
            self.shared.refresh_shared_catalog()?;
            let current = targets::object(self, target)?;
            if current.address == first.address && current.incarnation == first.incarnation {
                guard.retain();
                return Ok(current);
            }
        }
    }
}

fn error(state: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: state.into(),
        message: message.into(),
    }
}
