//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind foreign declaration execution to retained registries, fresh catalog scopes and the session transaction.
use crate::Engine;
use uqa_execution::schema::foreign_creation::{
    entry::{ForeignCatalogWrite, ForeignCreationTransactions},
    ForeignCreationContext, ForeignCreationNamespace, ForeignCreationRegistry, ForeignSecurityRead,
    ForeignServersRead, ForeignServersWrite, ForeignTablesRead,
};
use uqa_sql::catalog::resolution::RelationKind;
use uqa_sql::{schema::foreign_tables::ForeignSchemaContext, SQLError};
use uqa_storage::StorageBackendResult;
impl Engine {
    pub(crate) fn foreign_schema_context(&self) -> ForeignSchemaContext<'_> {
        ForeignSchemaContext {
            types: self,
            schema: self,
            bindings: self,
            references: self,
            sequences: self,
        }
    }
    pub(crate) fn foreign_creation_context(&self) -> ForeignCreationContext<'_> {
        ForeignCreationContext {
            routine_names: self,
            invocation: self.routine_invocation_context(),
            creation: self.relation_creation_context(),
            identities: self.catalog_identity_reservation_context(),
            schema: self.foreign_schema_context(),
            namespace: self,
            registry: self,
            publication: self,
            catalog: self.storage.catalog.as_deref(),
            changes: self,
            sequences: self.implicit_sequence_context(),
            ownership: self.implicit_ownership_context(),
            notices: self.query_runtime_view().notices,
            allocate_identity: crate::new_table_object_id,
        }
    }
}
impl ForeignRegistryReads for Engine {
    fn relations(&self) -> uqa_execution::catalog::foreign::reads::ForeignCatalogRead<'_> {
        Box::new(self.durable.foreign_catalog.read())
    }
    fn wrappers(&self) -> uqa_execution::catalog::foreign::reads::ForeignWrappersRead<'_> {
        Box::new(self.durable.foreign_wrappers.read())
    }
    fn user_mappings(&self) -> uqa_execution::catalog::foreign::reads::UserMappingsRead<'_> {
        Box::new(self.durable.user_mappings.read())
    }
    fn servers(&self) -> ForeignServersRead<'_> {
        Box::new(self.durable.foreign_servers.read())
    }
    fn tables(&self) -> ForeignTablesRead<'_> {
        Box::new(self.durable.foreign_catalog.tables())
    }
    fn security(&self) -> ForeignSecurityRead<'_> {
        Box::new(self.durable.foreign_catalog.security())
    }
}
impl ForeignCreationRegistry for Engine {
    fn wrappers_write(&self) -> uqa_execution::schema::foreign_creation::ForeignWrappersWrite<'_> {
        Box::new(self.durable.foreign_wrappers.write())
    }
    fn user_mappings_write(
        &self,
    ) -> uqa_execution::schema::foreign_creation::UserMappingsWrite<'_> {
        Box::new(self.durable.user_mappings.write())
    }
    fn servers_write(&self) -> ForeignServersWrite<'_> {
        Box::new(self.durable.foreign_servers.write())
    }
}
impl ForeignCreationNamespace for Engine {
    fn synchronize_catalog_registries(&self) -> StorageBackendResult<()> {
        Engine::synchronize_catalog_registries(self)
    }

    fn relation_kind_at(&self, name: &str) -> StorageBackendResult<Option<RelationKind>> {
        Engine::relation_kind_at(self, name)
    }
}
impl ForeignCreationTransactions for Engine {
    fn with_foreign_catalog_write(&self, write: ForeignCatalogWrite<'_>) -> Result<(), SQLError> {
        self.with_implicit_definition_transaction(|engine| {
            write(&engine.foreign_creation_context())
        })
    }
}

use uqa_execution::catalog::foreign::reads::ForeignRegistryReads;
