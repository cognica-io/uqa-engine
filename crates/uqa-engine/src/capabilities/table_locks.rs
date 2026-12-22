//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind explicit relation locking to live catalogs and transaction-owned lock marks.

use crate::Engine;
use uqa_core::memory::{Produced, ProductionControl};
use uqa_execution::{
    row_locks::{
        binding::{RelationDefinitionSession, RelationLockCatalog, RelationLockSession},
        shared_objects::{SharedCatalogLock, SharedObjectLockSession},
        RelationLockMode, ScopedRelationLock,
    },
    statement::table_locks::{
        TableLockCatalog, TableLockContext, TableLockMetadata, TableLockSession,
    },
};
use uqa_sql::catalog::roles::RoleDefinitions;
use uqa_sql::catalog::roles::RoleReference;
use uqa_sql::{
    catalog::{resolution::RelationResolution, stored_view::StoredView},
    SQLError,
};

impl Engine {
    pub(crate) fn sql_relation_lock_key(&self, name: &str) -> Result<u64, SQLError> {
        self.relation_lock_identity(name).map(|(key, _)| key)
    }

    pub(crate) fn relation_lock_identity(
        &self,
        name: &str,
    ) -> Result<(u64, Option<u32>), SQLError> {
        let relation =
            uqa_core::RelationIdentity::from_legacy_name(name).map_err(SQLError::Internal)?;
        if let Some(oid) = self
            .table_relation_oid(&relation)
            .or_else(|| uqa_sql::catalog::system_relation_oid(&relation.schema, &relation.name))
        {
            return Ok((self.row_locks.relation_oid_key(oid), Some(oid)));
        }
        let catalog = self.catalog_execution();
        let mut resolution = catalog.session.relation_name_resolution();
        resolution.set_lookup_mode(uqa_execution::catalog::RelationLookupMode::Bound);
        let oid = uqa_execution::catalog::projection::resolved_relation_dependency_with_control(
            &catalog.catalog_read_view(),
            &resolution,
            &relation.qualified_name(),
            &ProductionControl::uncontrolled(),
        )?;
        let key = oid.map_or_else(
            || self.row_locks.table_key(name),
            |oid| self.row_locks.relation_oid_key(oid),
        );
        Ok((key, oid))
    }

    fn table_relation_oid(&self, relation: &uqa_core::RelationIdentity) -> Option<u32> {
        if let Some(table) = self.storage.tables.read().get(relation).cloned() {
            if table.persistence == uqa_sql::ast::RelationPersistence::Temporary {
                self.session.record_temporary_access();
            }
            return Some(table.relation_oids().relation);
        }
        if let Some(view) = self.durable.views.read().get(relation) {
            return Some(view.relation_oids().relation);
        }
        self.durable
            .foreign_catalog
            .tables()
            .get(relation)
            .map(|table| table.relation_oids().relation)
    }

    pub(crate) fn table_lock_context(&self) -> TableLockContext<'_> {
        TableLockContext {
            catalog: self,
            roles: self,
            session: self,
        }
    }
}

impl TableLockCatalog for Engine {
    fn resolve(&self, name: &str, bound: bool) -> Result<RelationResolution, SQLError> {
        if bound {
            self.resolve_bound_relation_kind(name)
        } else {
            self.resolve_visible_relation_kind(name)
        }
    }

    fn table(
        &self,
        name: &str,
        _roles: &RoleDefinitions,
    ) -> Result<Option<TableLockMetadata>, SQLError> {
        let relation =
            uqa_core::RelationIdentity::from_legacy_name(name).map_err(SQLError::Internal)?;
        self.storage
            .tables
            .read()
            .get(&relation)
            .map(|table| {
                Ok(TableLockMetadata {
                    object_id: table.object_id(),
                    security: table.security(),
                })
            })
            .transpose()
    }

    fn view(&self, name: &str) -> Result<Option<StoredView>, SQLError> {
        let relation =
            uqa_core::RelationIdentity::from_legacy_name(name).map_err(SQLError::Internal)?;
        Ok(self.durable.views.read().get(&relation).cloned())
    }

    fn descendants(&self, name: &str) -> Result<Vec<String>, SQLError> {
        self.hierarchy_scan_tables(name, true)
    }
}

impl TableLockSession for Engine {
    fn in_transaction_block(&self) -> bool {
        Engine::in_transaction_block(self)
    }
    fn current_role(&self) -> RoleReference {
        self.current_role()
    }
}

impl RelationLockSession for Engine {
    fn acquire(
        &self,
        name: &str,
        mode: RelationLockMode,
        nowait: bool,
    ) -> Result<Option<ScopedRelationLock<'_>>, SQLError> {
        self.prepare_transaction_lock_wait()?;
        let table = self.sql_relation_lock_key(name)?;
        let marks = self.temporary_relation_lock_marks()?;
        if nowait {
            self.row_locks.try_acquire_scoped_relation(
                self.session_id,
                table,
                mode,
                marks,
                &self.runtime.cancellation,
            )
        } else {
            self.row_locks
                .acquire_scoped_relation(
                    self.session_id,
                    table,
                    mode,
                    marks,
                    &self.runtime.cancellation,
                )
                .map(Some)
        }
    }
    fn refresh_after_wait(&self) -> Result<(), SQLError> {
        self.refresh_explicit_statement_snapshot()
    }
}

impl RelationDefinitionSession for Engine {
    fn prepare_definition_write(&self) -> Result<(), SQLError> {
        self.prepare_explicit_transaction_writer().map(|_| ())
    }
}

impl Engine {
    pub(super) fn acquire_catalog_lock(
        &self,
        target: SharedCatalogLock<'_>,
        mode: RelationLockMode,
        block: bool,
    ) -> Result<Option<ScopedRelationLock<'_>>, SQLError> {
        self.prepare_transaction_lock_wait()?;
        let key = self.row_locks.shared_catalog_key(target);
        let marks = self.temporary_relation_lock_marks()?;
        if block {
            self.row_locks
                .acquire_scoped_relation(
                    self.session_id,
                    key,
                    mode,
                    marks,
                    &self.runtime.cancellation,
                )
                .map(Some)
        } else {
            self.row_locks.try_acquire_scoped_relation(
                self.session_id,
                key,
                mode,
                marks,
                &self.runtime.cancellation,
            )
        }
    }
}

impl SharedObjectLockSession for Engine {
    fn acquire_shared_catalog(
        &self,
        target: SharedCatalogLock<'_>,
        mode: RelationLockMode,
    ) -> Result<ScopedRelationLock<'_>, SQLError> {
        Ok(self
            .acquire_catalog_lock(target, mode, true)?
            .expect("waiting lock returns an acquisition"))
    }

    fn refresh_shared_catalog(&self) -> Result<(), SQLError> {
        self.refresh_explicit_statement_snapshot()
    }

    fn next_catalog_oid(&self) -> Result<u32, SQLError> {
        let durable = self
            .storage
            .backend
            .as_ref()
            .and_then(|backend| backend.identifier_allocator());
        self.row_locks.catalog_oids().next_oid(durable, || {
            let catalog = self.catalog_execution();
            uqa_execution::catalog::projection::largest_catalog_oid(
                &catalog.catalog_read_view(),
                &catalog.session.relation_name_resolution(),
            )
        })
    }
}

impl RelationLockCatalog for Engine {
    fn relation_object_id(&self, name: &str) -> Result<Option<[u8; 16]>, SQLError> {
        self.relation_object_id_with_control(name, &ProductionControl::uncontrolled())
    }
    fn relation_object_id_with_control(
        &self,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<[u8; 16]>, SQLError> {
        control.check()?;
        let reference = uqa_core::RelationIdentity::try_borrowed_reference(name).map_err(
            |error| match control.format(format_args!("{error}")) {
                Ok(message) => SQLError::Internal(message.into_parts().0),
                Err(error) => error.into(),
            },
        )?;
        let relation =
            reference.identity_with_control(uqa_core::RelationName::decoded("public"), control)?;
        if let Some(system) = uqa_sql::catalog::SystemRelation::at(&relation.schema, &relation.name)
        {
            return Ok(Some(system.object_id()));
        }
        if let Some(table) = self.storage.tables.read().get(&relation) {
            return Ok(Some(table.object_id()));
        }
        if let Some(view) = self.durable.views.read().get(&relation) {
            return Ok(Some(view.object_id));
        }
        if let Some(object_id) = self.durable.sequences.read().object_id(&relation) {
            return Ok(Some(*object_id));
        }
        if let Some(index) = self.durable.catalog_indexes.read().get(&relation) {
            return crate::catalog_indexes::index_definition(index)
                .map(|definition| definition.catalog.map(|catalog| catalog.identity.object_id))
                .map_err(|error| {
                    uqa_sql::catalog::errors::storage_error("index lock identity", &error)
                });
        }
        Ok(self
            .durable
            .foreign_catalog
            .tables()
            .get(&relation)
            .map(|table| table.object_id))
    }
    fn relation_catalog_oid(&self, name: &str) -> Result<Option<u32>, SQLError> {
        let relation =
            uqa_core::RelationIdentity::from_legacy_name(name).map_err(SQLError::Internal)?;
        Ok(self.table_relation_oid(&relation))
    }
    fn table_name(&self, object_id: [u8; 16]) -> Option<String> {
        self.table_name_with_control(object_id, &ProductionControl::uncontrolled())
            .expect("ordinary table identity lookup")
            .map(|name| {
                name.into_uncontrolled()
                    .expect("ordinary table identity name")
            })
    }
    fn table_name_with_control(
        &self,
        object_id: [u8; 16],
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<String>>, SQLError> {
        control.check()?;
        for (name, table) in self.storage.tables.read().iter() {
            control.check()?;
            if table.object_id() == object_id {
                return Ok(Some(name.qualified_name_with_control(control)?));
            }
        }
        Ok(None)
    }
    fn relation_name(&self, object_id: [u8; 16]) -> Option<String> {
        self.table_name(object_id)
            .or_else(|| {
                self.durable.views.read().iter().find_map(|(name, view)| {
                    (view.object_id == object_id).then(|| name.qualified_name())
                })
            })
            .or_else(|| {
                self.durable
                    .sequences
                    .read()
                    .object_ids()
                    .find_map(|(name, id)| (*id == object_id).then(|| name.qualified_name()))
            })
            .or_else(|| {
                self.durable
                    .foreign_catalog
                    .tables()
                    .iter()
                    .find_map(|(name, table)| {
                        (table.object_id == object_id).then(|| name.qualified_name())
                    })
            })
    }
}
