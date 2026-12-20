//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind schema privilege rules to live namespace registries and session identity.

use crate::Engine;
use parking_lot::MappedRwLockReadGuard;
use std::borrow::Cow;
use uqa_sql::catalog::graph_oids::GraphOidRegistry;
use uqa_sql::catalog::roles::identity::RoleSubject;
use uqa_sql::{
    catalog::security::{
        schema::SchemaACLPrivilege,
        schema_inquiry::{
            GraphNamespaceRead, SchemaPrivilegeCatalog, SchemaPrivilegeInquiry, SchemaRegistryRead,
        },
        BoundSchemaSecurity,
    },
    SQLError,
};

struct GraphNamesGuard<'a> {
    graphs: MappedRwLockReadGuard<'a, uqa_graph::GraphCatalog>,
    oids: MappedRwLockReadGuard<'a, GraphOidRegistry>,
}
impl GraphNamespaceRead for GraphNamesGuard<'_> {
    fn names(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        Box::new(self.graphs.keys().map(String::as_str))
    }
    fn contains(&self, name: &str) -> bool {
        self.graphs.contains_key(name)
    }
    fn namespace_oid(&self, name: &str) -> i64 {
        self.oids.get(name).map_or_else(
            || uqa_sql::catalog::oids::schema_oid(name),
            |oids| i64::from(oids.namespace),
        )
    }
}

impl SchemaPrivilegeCatalog for Engine {
    fn refresh_namespace_catalog(&self) -> Result<(), SQLError> {
        self.synchronize_catalog_registries().map_err(|error| {
            SQLError::Internal(format!("load schemas for privilege inquiry: {error}"))
        })
    }
    fn schemas(&self) -> SchemaRegistryRead<'_> {
        Box::new(self.durable.schemas.read())
    }
    fn graphs(&self) -> Box<dyn GraphNamespaceRead + '_> {
        Box::new(GraphNamesGuard {
            graphs: self.durable.graphs.read(),
            oids: self.durable.graph_catalog_oids.read(),
        })
    }
    fn temporary_namespace_oids(
        &self,
    ) -> Option<uqa_sql::catalog::temporary_namespace::TemporaryNamespaceOids> {
        self.temporary_namespace_oids()
    }
    fn temporary_schema_name(&self) -> String {
        self.temporary_schema_name()
    }
}

impl Engine {
    pub(crate) fn schema_privilege_inquiry(&self) -> SchemaPrivilegeInquiry<'_> {
        SchemaPrivilegeInquiry {
            catalog: self,
            names: self,
            roles: self,
        }
    }
    pub(crate) fn schema_has_privilege_for_role(
        &self,
        schema: &str,
        role: &(impl RoleSubject + ?Sized),
        privilege: SchemaACLPrivilege,
    ) -> bool {
        self.schema_privilege_inquiry()
            .schema_has_privilege_for_role(schema, role, privilege)
    }
    pub(crate) fn schema_security_for_privilege(
        &self,
        schema: &str,
    ) -> Option<BoundSchemaSecurity> {
        self.schema_privilege_inquiry()
            .schema_security_for_privilege(schema)
    }
    pub(crate) fn require_schema_privilege(
        &self,
        schema: &str,
        role: &(impl RoleSubject + ?Sized),
        privilege: SchemaACLPrivilege,
    ) -> Result<(), SQLError> {
        self.schema_privilege_inquiry()
            .require_schema_privilege(schema, role, privilege)
    }
}

use uqa_core::RelationIdentity;
use uqa_execution::schema::namespaces::relations::{
    RelationCreationContext, RelationCreationRuntime,
};
use uqa_execution::schema::types::relation_arrays::RelationArrayMetadata;
use uqa_sql::catalog::resolution::creation::{CreationRelationGuards, CreationRelationNames};
use uqa_storage::StorageBackendResult;

struct CreationNamesGuard<G>(G);
impl<G: std::ops::Deref<Target = crate::state::TableRegistryMap>> CreationRelationNames
    for CreationNamesGuard<G>
{
    fn contains(&self, relation: &RelationIdentity) -> bool {
        self.0.contains_key(relation)
    }
}
struct SequenceCreationNamesGuard<G>(G);
impl<G: std::ops::Deref<Target = uqa_execution::catalog::sequence::registry::SequenceCatalog>>
    CreationRelationNames for SequenceCreationNamesGuard<G>
{
    fn contains(&self, relation: &RelationIdentity) -> bool {
        self.0.contains_key(relation)
    }
}
struct ViewCreationNamesGuard<G>(G);
impl<G: std::ops::Deref<Target = uqa_sql::catalog::stored_view::ViewDefinitions>>
    CreationRelationNames for ViewCreationNamesGuard<G>
{
    fn contains(&self, relation: &RelationIdentity) -> bool {
        self.0.contains_key(relation)
    }
}
struct ForeignCreationNamesGuard<G>(G);
impl<G: std::ops::Deref<Target = uqa_execution::catalog::foreign::ForeignTables>>
    CreationRelationNames for ForeignCreationNamesGuard<G>
{
    fn contains(&self, relation: &RelationIdentity) -> bool {
        self.0.contains_key(relation)
    }
}
struct IndexCreationNamesGuard<G>(G);
impl<G: std::ops::Deref<Target = uqa_execution::catalog::index::registry::CatalogIndexes>>
    CreationRelationNames for IndexCreationNamesGuard<G>
{
    fn contains(&self, relation: &RelationIdentity) -> bool {
        self.0.contains_key(relation)
    }
}
impl CreationRelationGuards for Engine {
    fn named_type_exists(&self, identity: &RelationIdentity) -> bool {
        let user_type = uqa_execution::catalog::projection::named_type_exists(
            self.durable.domains.read().values(),
            self.durable.enums.read().values(),
            self.durable.composites.read().values(),
            self.durable.shells.read().values(),
            self.durable.ranges.read().values(),
            identity,
        );
        if user_type {
            return true;
        }
        let views = self.durable.views.snapshot();
        let foreign = self.durable.foreign_catalog.snapshot().tables_snapshot();
        // Release the registry lock before reading individual table metadata.
        let tables = self.storage.tables.read().clone();
        let tables = tables
            .iter()
            .map(|(name, table)| (name, table_array_metadata(table)));
        let views = views.iter().map(|(name, view)| {
            (
                name,
                RelationArrayMetadata {
                    array_oid: view.relation_oids().array_type,
                    recorded_name: view.row_type_array_name.as_deref().map(Cow::Borrowed),
                },
            )
        });
        let foreign = foreign.iter().map(|(name, table)| {
            (
                name,
                RelationArrayMetadata {
                    array_oid: table.relation_oids().array_type,
                    recorded_name: table.row_type_array_name.as_deref().map(Cow::Borrowed),
                },
            )
        });
        uqa_execution::schema::types::relation_arrays::type_name_exists(
            tables.chain(views).chain(foreign),
            identity,
        )
    }
    fn tables(&self) -> Box<dyn CreationRelationNames + '_> {
        Box::new(CreationNamesGuard(self.storage.tables.read()))
    }
    fn views(&self) -> Box<dyn CreationRelationNames + '_> {
        Box::new(ViewCreationNamesGuard(self.durable.views.read()))
    }
    fn sequences(&self) -> Box<dyn CreationRelationNames + '_> {
        Box::new(SequenceCreationNamesGuard(self.durable.sequences.read()))
    }
    fn foreign_tables(&self) -> Box<dyn CreationRelationNames + '_> {
        Box::new(ForeignCreationNamesGuard(
            self.durable.foreign_catalog.tables(),
        ))
    }
    fn indexes(&self) -> Box<dyn CreationRelationNames + '_> {
        Box::new(IndexCreationNamesGuard(self.durable.catalog_indexes.read()))
    }
    fn composite_types(&self) -> Box<dyn CreationRelationNames + '_> {
        Box::new(CompositeNamesGuard(self.durable.composites.read()))
    }
}

/// The composite registry is keyed by qualified type name, which is also the composite relation's name.
struct CompositeNamesGuard<G>(G);
impl<G: std::ops::Deref<Target = uqa_execution::catalog::composite_type::CompositeRegistry>>
    CreationRelationNames for CompositeNamesGuard<G>
{
    fn contains(&self, relation: &RelationIdentity) -> bool {
        self.0.contains_key(&relation.qualified_name())
    }
}
impl RelationCreationRuntime for Engine {
    fn script_objects(&self) -> Option<uqa_execution::catalog::extensions::ScriptObjects<'_>> {
        uqa_execution::catalog::extensions::ScriptObjects::active(self, || self.catalog_execution())
    }
    fn placement_defaults(
        &self,
    ) -> uqa_sql::schema::table_creation::placement::RelationPlacementDefaults {
        use uqa_sql::semantics::parameters::catalog::{
            DEFAULT_TABLESPACE_SETTING, DEFAULT_TABLE_ACCESS_METHOD_SETTING,
        };
        uqa_sql::schema::table_creation::placement::RelationPlacementDefaults {
            tablespace: self.session.setting(DEFAULT_TABLESPACE_SETTING),
            access_method: self.session.setting(DEFAULT_TABLE_ACCESS_METHOD_SETTING),
        }
    }

    fn relation_array_name(&self, relation: &RelationIdentity, array_oid: u32) -> Option<String> {
        let views = self.durable.views.snapshot();
        let foreign = self.durable.foreign_catalog.snapshot().tables_snapshot();
        let table = self.storage.tables.read().get(relation).cloned();
        uqa_execution::schema::types::relation_arrays::current_array_name(
            [
                table.as_deref().map(table_array_metadata),
                views.get(relation).map(|view| RelationArrayMetadata {
                    array_oid: view.relation_oids().array_type,
                    recorded_name: view.row_type_array_name.as_deref().map(Cow::Borrowed),
                }),
                foreign.get(relation).map(|table| RelationArrayMetadata {
                    array_oid: table.relation_oids().array_type,
                    recorded_name: table.row_type_array_name.as_deref().map(Cow::Borrowed),
                }),
            ]
            .into_iter()
            .flatten(),
            array_oid,
        )
    }
    fn displace_generated_array(&self, identity: &RelationIdentity) -> Result<bool, SQLError> {
        let context = self.type_lifecycle_context();
        uqa_execution::schema::types::arrays::displace_array_type(
            &context.creation,
            context.registries,
            identity,
        )
    }
    fn displace_relation_array(&self, identity: &RelationIdentity) -> Result<bool, SQLError> {
        uqa_execution::schema::types::relation_arrays::displace(
            self.relation_array_context(),
            &self.relation_creation_context(),
            identity,
        )
    }
    fn synchronize_catalog_registries(&self) -> StorageBackendResult<()> {
        Engine::synchronize_catalog_registries(self)
    }
    fn synchronize_table_catalog(&self) -> StorageBackendResult<()> {
        Engine::synchronize_table_catalog(self)
    }
    fn synchronize_table_data(&self) -> StorageBackendResult<()> {
        Engine::synchronize_table_data(self)
    }
    fn backend_transaction_is_deferred(&self) -> bool {
        Engine::backend_transaction_is_deferred(self)
    }
    fn fence_catalog_writer_and_refresh_snapshot(&self) -> Result<(), SQLError> {
        Engine::fence_catalog_writer_and_refresh_snapshot(self)
    }
    fn create_temporary_namespace(&self) -> Result<(), SQLError> {
        let oids = self
            .catalog_identity_reservation_context()
            .allocator(uqa_execution::catalog::identity::allocate_catalog_object_id)
            .allocate_temporary_namespace_oids(|oid| {
                Ok(uqa_execution::schema::namespaces::identity::namespace_oid_in_use(self, oid))
            })?;
        self.session.state.write().temporary_namespace = Some(oids);
        self.runtime.invalidate_catalog_views();
        Ok(())
    }
}

fn table_array_metadata(table: &crate::TableState) -> RelationArrayMetadata<'_> {
    RelationArrayMetadata {
        array_oid: table.relation_oids().array_type,
        recorded_name: table.row_type_array_name.read().clone().map(Cow::Owned),
    }
}
impl Engine {
    pub(crate) fn relation_creation_context(&self) -> RelationCreationContext<'_> {
        RelationCreationContext {
            defaults: self,
            tuples: self,
            names: self,
            roles: self,
            locks: self,
            schemas: self,
            database: self,
            state: self,
            relations: self,
            runtime: self,
        }
    }
}
