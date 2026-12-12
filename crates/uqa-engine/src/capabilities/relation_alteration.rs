//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind relation metadata, rename dependencies and role-transfer catalogs to their current owners.
use crate::Engine;
use std::collections::BTreeMap;
use uqa_core::RelationIdentity;
use uqa_execution::schema::{
    relation_alteration::{
        RelationRenameDependencies, RoleTargetSchemaAccess, RoleTransferContext,
    },
    sequences::role_ownership::{OwnedSequenceSecurityCatalog, OwnedSequenceSecurityRead},
};
use uqa_sql::catalog::resolution::{CatalogRelationKind, RelationKind, RelationKindCatalog};
use uqa_sql::catalog::roles::RoleReference;
use uqa_sql::{
    catalog::resolution::RelationResolution, schema::relation_alteration::RelationAlterNames,
    SQLError,
};
use uqa_storage::StorageBackendResult;

impl Engine {
    pub(crate) fn role_transfer_context(&self) -> RoleTransferContext<'_> {
        RoleTransferContext {
            roles: self,
            session: self,
            schemas: self,
            locks: self,
        }
    }
}

impl RelationKindCatalog for Engine {
    fn bound_relation_catalog_kind(
        &self,
        relation: &RelationIdentity,
        kind: RelationKind,
    ) -> Result<CatalogRelationKind, SQLError> {
        self.catalog_execution()
            .bound_relation_catalog_kind(relation, kind)
    }
}

impl RelationAlterNames for Engine {
    fn resolve_relation_kind(&self, name: &str) -> Result<RelationResolution, SQLError> {
        self.resolve_visible_relation_kind(name)
    }
    fn relation_kind_at(&self, name: &str) -> Result<Option<RelationKind>, String> {
        Engine::relation_kind_at(self, name).map_err(|error| error.to_string())
    }
}
impl RelationRenameDependencies for Engine {
    fn column_rename_context(
        &self,
    ) -> uqa_execution::schema::relation_alteration::ColumnRenameContext<'_> {
        uqa_execution::schema::relation_alteration::ColumnRenameContext {
            views: self.view_reference_context(),
            routines: self.routine_rewrite_context(),
            events: self.event_lifecycle_context(),
            values: self.composite_value_context(),
            statistics: self.statistics_context(),
            publications: self.publication_context(),
            changes: self,
            tuples: self,
        }
    }
    fn rewrite_views(
        &self,
        renames: &BTreeMap<RelationIdentity, RelationIdentity>,
    ) -> StorageBackendResult<()> {
        self.rewrite_view_relation_references(renames)
    }
    fn rewrite_routines(
        &self,
        from: &RelationIdentity,
        to: &RelationIdentity,
    ) -> Result<(), String> {
        self.rewrite_routine_relation_references(from, to)
            .map_err(|error| error.to_string())
    }
    fn rename_events(
        &self,
        from: &RelationIdentity,
        to: &RelationIdentity,
    ) -> StorageBackendResult<()> {
        uqa_execution::schema::events::rename_relation_events(
            &self.event_catalog_context(),
            from,
            to,
        )
    }
}
impl RoleTargetSchemaAccess for Engine {
    fn require_schema_create(&self, schema: &str, role: &RoleReference) -> Result<(), SQLError> {
        self.require_schema_privilege(
            schema,
            role,
            crate::schema_security::SchemaACLPrivilege::Create,
        )
    }
}
impl OwnedSequenceSecurityCatalog for Engine {
    fn owned_sequences(&self, table_object_id: [u8; 16]) -> Vec<RelationIdentity> {
        self.durable
            .sequences
            .read()
            .states()
            .filter_map(|(relation, state)| {
                state
                    .owner
                    .is_some_and(|owner| owner.table_object_id == table_object_id)
                    .then_some(relation.clone())
            })
            .collect()
    }
    fn security_registry(&self) -> OwnedSequenceSecurityRead<'_> {
        Box::new(self.durable.sequences.security())
    }
}
