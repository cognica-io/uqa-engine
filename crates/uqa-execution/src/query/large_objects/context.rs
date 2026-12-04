//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Run large object catalog changes inside the session's retained transaction.

use super::{LargeObjectDescriptors, PageChange, PageStore};
use crate::{
    catalog::{
        comments::{self, CommentPublication},
        identity::reserve_new_catalog_oid,
        large_objects::persist,
        security::{
            default_acl::DefaultAclPublication,
            roles::{dependencies::retain_created_owner, locking::RoleLockContext},
        },
        security_labels::{self, SecurityLabelPublication},
        CatalogReadView,
    },
    row_locks::{shared_objects::SharedCatalogLock, RelationLockMode},
    schema::{
        namespaces::SchemaStatementWriter, publication::dependencies::CatalogPublicationChanges,
    },
};
use parking_lot::Mutex;
use std::ops::DerefMut;
use uqa_core::memory::ProductionControl;
use uqa_sql::{
    catalog::{
        dependencies::{ObjectAddress, LARGE_OBJECT_CLASS},
        roles::{memberships::role_inherits, RoleReferenceNames},
        security::large_objects::{LargeObjectPrivilege, LargeObjects},
    },
    SQLError,
};
use uqa_storage::{read_control::StorageReadControl, CatalogFacade};

pub type DefinitionOperation<'a> = Box<dyn FnOnce() -> Result<u32, SQLError> + 'a>;
pub trait LargeObjectSession {
    fn read_only(&self) -> bool;
    fn compatibility_privileges(&self) -> bool;
    fn page_control(&self, control: &ProductionControl<'_>)
        -> Result<StorageReadControl, SQLError>;
    fn descriptors(&self) -> &Mutex<LargeObjectDescriptors>;
    fn objects(&self) -> LargeObjects;
    fn objects_write(&self) -> Box<dyn DerefMut<Target = LargeObjects> + '_>;
    fn snapshot(&self, control: &ProductionControl<'_>) -> Result<CatalogReadView, SQLError>;
    fn current_pages(&self, oid: u32) -> Option<PageStore>;
    fn with_definition_write(&self, operation: DefinitionOperation<'_>) -> Result<u32, SQLError>;
    fn change_pages(
        &self,
        oid: u32,
        change: PageChange<'_>,
        storage: &StorageReadControl,
    ) -> Result<(), SQLError>;
}

pub struct LargeObjectContext<'a> {
    pub state: &'a dyn LargeObjectSession,
    pub roles: RoleLockContext<'a>,
    pub names: &'a dyn RoleReferenceNames,
    pub defaults: &'a dyn DefaultAclPublication,
    pub labels: &'a dyn SecurityLabelPublication,
    pub comments: &'a dyn CommentPublication,
    pub changes: &'a dyn CatalogPublicationChanges,
    pub writer: &'a dyn SchemaStatementWriter,
    pub catalog: Option<&'a dyn CatalogFacade>,
}

impl LargeObjectContext<'_> {
    pub(crate) fn lock_object(&self, oid: u32) -> Result<(), SQLError> {
        let guard = self.roles.session.acquire_shared_catalog(
            SharedCatalogLock::Object {
                class_id: LARGE_OBJECT_CLASS,
                oid,
            },
            RelationLockMode::AccessExclusive,
        )?;
        self.roles.session.refresh_shared_catalog()?;
        guard.retain();
        Ok(())
    }

    pub(super) fn create(
        &self,
        oid: u32,
        initial: Option<&[u8]>,
        storage: &StorageReadControl,
        control: &ProductionControl<'_>,
    ) -> Result<u32, SQLError> {
        self.state.with_definition_write(Box::new(|| {
            let owner = self.roles.bind(&self.names.current_role())?;
            let oid = if oid == 0 {
                reserve_new_catalog_oid(
                    self.roles.session,
                    LARGE_OBJECT_CLASS,
                    "large object",
                    |candidate| Ok(self.state.objects().contains_key(&(candidate as u32))),
                )? as u32
            } else {
                self.lock_object(oid)?;
                oid
            };
            retain_created_owner(self.roles, &owner)?;
            self.writer.prepare_writer()?;
            {
                let defaults = self.defaults.default_acls();
                let mut objects = self.state.objects_write();
                objects.create_at(oid, owner.identity(), &defaults)?;
                if let Some(catalog) = self.catalog {
                    persist(catalog, oid, Some(objects.require_object(oid)?))?;
                }
            }
            self.changes.catalog_registry_changed();
            if let Some(bytes) = initial {
                self.check_write(oid, control)?;
                self.state
                    .change_pages(oid, PageChange::Write(0, bytes), storage)?;
            }
            Ok(oid)
        }))
    }

    pub(super) fn unlink(&self, oid: u32, storage: &StorageReadControl) -> Result<(), SQLError> {
        self.state
            .with_definition_write(Box::new(|| {
                self.lock_object(oid)?;
                let owner = self.state.objects().require_object(oid)?.owner;
                if !self.state.compatibility_privileges()
                    && !role_inherits(
                        &self.roles.roles.role_definitions(),
                        &self.roles.roles.role_memberships(),
                        &self.names.current_role(),
                        &owner,
                    )
                {
                    return Err(super::error(
                        "42501",
                        format!("must be owner of large object {oid}"),
                    ));
                }
                self.writer.prepare_writer()?;
                self.state.descriptors().lock().unlink(oid);
                self.state.change_pages(oid, PageChange::Clear, storage)?;
                security_labels::remove_objects(
                    self.labels,
                    self.roles.session,
                    std::iter::once(ObjectAddress::whole(LARGE_OBJECT_CLASS, oid)),
                )?;
                comments::remove(self.comments, LARGE_OBJECT_CLASS, &[oid].into())?;
                if let Some(catalog) = self.catalog {
                    persist(catalog, oid, None)?;
                }
                self.state.objects_write().remove(&oid)?;
                self.changes.catalog_registry_changed();
                Ok(oid)
            }))
            .map(|_| ())
    }

    pub(super) fn read_snapshot(
        &self,
        oid: u32,
        control: &ProductionControl<'_>,
    ) -> Result<Option<PageStore>, SQLError> {
        let snapshot = self.state.snapshot(control)?;
        let definitions = &snapshot.snapshot().definitions;
        let metadata = definitions.large_objects.require_object(oid)?;
        if !self.state.compatibility_privileges()
            && !metadata.allows(
                &definitions.roles,
                &definitions.role_memberships,
                &self.names.current_role(),
                LargeObjectPrivilege::Select,
                false,
                control,
            )?
        {
            return Err(permission_denied(oid));
        }
        Ok(snapshot.large_object_page_store(oid))
    }

    pub(super) fn check_write(
        &self,
        oid: u32,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let objects = self.state.objects();
        let metadata = objects.require_object(oid)?;
        if self.state.compatibility_privileges() {
            return Ok(());
        }
        let current = self.names.current_role();
        let roles = self.roles.roles.role_definitions();
        let memberships = self.roles.roles.role_memberships();
        for privilege in [LargeObjectPrivilege::Select, LargeObjectPrivilege::Update] {
            if !metadata.allows(&roles, &memberships, &current, privilege, false, control)? {
                return Err(permission_denied(oid));
            }
        }
        Ok(())
    }
}

fn permission_denied(oid: u32) -> SQLError {
    super::error("42501", format!("permission denied for large object {oid}"))
}
