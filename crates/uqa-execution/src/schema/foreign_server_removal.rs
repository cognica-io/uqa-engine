//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind foreign catalog lifetimes in written order before deleting their combined dependency closure.

use super::foreign_objects::ForeignTarget;
use uqa_sql::ast::ForeignUsageTarget as ForeignKind;

use crate::{
    row_locks::{
        binding::RelationDefinitionSession,
        shared_objects::{SharedCatalogLock, SharedObjectLockSession},
        RelationLockMode,
    },
    schema::{
        deletion::CatalogRemovalInputs,
        foreign_creation::{ForeignCreationNamespace, ForeignCreationRegistry},
        publication::dependencies::CatalogPublicationChanges,
    },
};
use uqa_sql::{
    ast::DropStmt,
    catalog::{
        dependencies::ObjectAddress,
        roles::{guards::RoleCatalogGuards, RoleReferenceNames},
    },
    SQLError,
};
use uqa_storage::{CatalogFacade, StorageBackendError};

pub struct ForeignCatalogRemovalContext<'a> {
    pub publication: ForeignServerRemovalPublication<'a>,
    pub namespace: &'a dyn ForeignCreationNamespace,
    pub locks: &'a dyn SharedObjectLockSession,
    pub writer: &'a dyn RelationDefinitionSession,
    pub roles: &'a dyn RoleCatalogGuards,
    pub session: &'a dyn RoleReferenceNames,
    pub deletion: &'a dyn CatalogRemovalInputs,
    pub notices: &'a crate::query::NoticeQueue,
}

/// Retain the existing server API name while sharing its transaction and object-binding context.
pub type ForeignServerRemovalContext<'a> = ForeignCatalogRemovalContext<'a>;

pub struct ForeignServerRemovalPublication<'a> {
    pub locks: &'a dyn SharedObjectLockSession,
    pub registry: &'a dyn ForeignCreationRegistry,
    pub catalog: Option<&'a dyn CatalogFacade>,
    pub changes: &'a dyn CatalogPublicationChanges,
}

impl ForeignCatalogRemovalContext<'_> {
    pub fn drop_servers(&self, statement: &DropStmt) -> Result<(), SQLError> {
        self.drop_objects(statement, ForeignKind::Server)
    }

    pub fn drop_wrappers(&self, statement: &DropStmt) -> Result<(), SQLError> {
        self.drop_objects(statement, ForeignKind::DataWrapper)
    }

    fn drop_objects(&self, statement: &DropStmt, kind: ForeignKind) -> Result<(), SQLError> {
        self.refresh()?;
        let mut originals = Vec::new();
        for name in &statement.names {
            let Some(address) = self.bind(name, statement.if_exists, kind)? else {
                self.notices.push(kind.notice(name));
                continue;
            };
            if !originals.contains(&address) {
                originals.push(address);
            }
        }
        self.delete(originals, statement.cascade)
    }

    /// The direct API returns false for a missing server and uses the same authority, locks and RESTRICT deletion as SQL.
    pub fn drop_server(&self, name: &str) -> Result<bool, SQLError> {
        self.refresh()?;
        let Some(address) = self.bind(name, true, ForeignKind::Server)? else {
            return Ok(false);
        };
        self.delete(vec![address], false)?;
        Ok(true)
    }

    fn refresh(&self) -> Result<(), SQLError> {
        self.namespace
            .synchronize_catalog_registries()
            .map_err(storage_error)
    }

    /// `get_object_address` repeats the name lookup after waiting on the original object. Ownership is checked only after that lifetime has been retained.
    fn bind(
        &self,
        name: &str,
        if_exists: bool,
        kind: ForeignKind,
    ) -> Result<Option<ObjectAddress>, SQLError> {
        loop {
            let initial = ForeignTarget::lookup(kind, self.publication.registry, name);
            let Some(initial) = initial else {
                return if if_exists {
                    Ok(None)
                } else {
                    Err(kind.missing(name))
                };
            };
            let guard = self.locks.acquire_shared_catalog(
                SharedCatalogLock::Object {
                    class_id: initial.address().class_id,
                    oid: initial.address().object_id,
                },
                RelationLockMode::AccessExclusive,
            )?;
            self.locks.refresh_shared_catalog()?;
            let current = ForeignTarget::lookup(kind, self.publication.registry, name);
            let Some(current) = current.filter(|current| {
                current.address() == initial.address()
                    && current.incarnation() == initial.incarnation()
            }) else {
                continue;
            };
            current.ensure_authority(self)?;
            guard.retain();
            return Ok(Some(current.address()));
        }
    }

    fn delete(&self, originals: Vec<ObjectAddress>, cascade: bool) -> Result<(), SQLError> {
        if originals.is_empty() {
            return Ok(());
        }
        self.writer.prepare_definition_write()?;
        crate::schema::deletion::perform_deletion(
            &self.deletion.catalog_removal_context(),
            |_| Ok(originals.clone()),
            cascade,
        )
    }
}

impl ForeignServerRemovalPublication<'_> {
    pub(crate) fn remove_role_grants(
        &self,
        kind: ForeignKind,
        name: &str,
        address: ObjectAddress,
        object_id: [u8; 16],
        roles: &std::collections::BTreeSet<uqa_sql::catalog::roles::RoleIdentity>,
    ) -> Result<(), SQLError> {
        let guard = self.locks.acquire_shared_catalog(
            SharedCatalogLock::Tuple {
                class_id: address.class_id,
                oid: address.object_id,
            },
            RelationLockMode::Exclusive,
        )?;
        self.locks.refresh_shared_catalog()?;
        let Some(mut object) = ForeignTarget::lookup(kind, self.registry, name)
            .filter(|object| object.address() == address && object.incarnation() == object_id)
        else {
            return Ok(());
        };
        let (owner, before) = object.usage_acl();
        let mut acl = before.as_ref().map(|entries| entries.to_vec());
        uqa_sql::catalog::security::drop_owned::object(owner, &mut acl, roles)?;
        if acl.as_deref() != before.as_deref() {
            guard.retain();
            object.set_usage_acl(acl)?;
            object.publish(self.registry, self.catalog, self.changes)?;
        }
        Ok(())
    }

    pub fn remove_user_mapping(
        &self,
        key: uqa_sql::catalog::foreign_user_mapping::UserMappingKey,
        object_id: [u8; 16],
    ) -> Result<(), SQLError> {
        let mappings = self.registry.user_mappings().clone();
        if mappings
            .get(&key)
            .is_none_or(|mapping| mapping.object_id != object_id)
        {
            return Err(SQLError::Internal(
                "foreign user mapping changed before catalog removal".into(),
            ));
        }
        crate::catalog::foreign::user_mappings::publish(
            self.registry,
            self.catalog,
            self.changes,
            mappings,
            key,
            None,
        )
    }

    /// The dependency plan has removed every dependent and retains this server's object lock; do not reauthorize those dependents against the invoking role.
    pub fn remove(&self, name: &str, object_id: [u8; 16]) -> Result<(), SQLError> {
        let tuple = self
            .registry
            .servers()
            .get(name)
            .filter(|server| server.metadata.object_id == object_id)
            .map(crate::catalog::foreign::servers::ServerTuple::from)
            .ok_or_else(|| {
                SQLError::Internal(format!(
                    "foreign server `{name}` changed before catalog removal"
                ))
            })?;
        tuple.lock(name, self.locks, self.registry)?;
        let mut next = self.registry.servers().clone();
        next.remove(name)?;
        if let Some(catalog) = self.catalog {
            catalog.drop_foreign_server(name).map_err(storage_error)?;
        }
        **self.registry.servers_write() = next;
        self.changes.catalog_registry_changed();
        Ok(())
    }
}

fn storage_error(error: StorageBackendError) -> SQLError {
    uqa_sql::catalog::errors::storage_error("DROP SERVER", &error)
}
