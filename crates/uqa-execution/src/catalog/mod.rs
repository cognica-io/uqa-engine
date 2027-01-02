//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Immutable catalog inputs and runtime catalog projections.

use uqa_core::memory::RetainedValue;
use uqa_sql::catalog::roles::{RoleDefinitions, RoleMemberships};
use uqa_sql::catalog::security::schema_registry::SchemaRegistry;
use uqa_sql::catalog::table_definition::SharedTableDefinition;
use uqa_sql::catalog::table_metadata::SharedTableMetadata;
pub mod analyzers;
pub(crate) mod arguments;
pub mod collations;
pub mod comments;
pub mod composite_type;
pub mod domain;
pub mod enum_type;
pub mod event_triggers;
pub mod foreign;
mod foreign_keys;
pub mod hierarchy;
pub mod identity;
#[cfg(test)]
mod image_input_tests;
pub mod image_validation;
pub mod large_objects;
mod named_tuples;
pub use named_tuples::{CatalogRecordSnapshot, NamedTupleStorage};
pub mod casts;
pub mod extensions;
pub mod index_support;
pub mod object_annotation;
pub mod operators;
pub mod publications;
pub mod range_type;
pub mod replication_origins;
pub mod replication_slots;
pub mod security;
pub mod security_labels;
pub mod sequence;
pub mod shell_type;
pub mod statistics;
pub mod subscriptions;
pub mod table_capture;
pub mod table_image;
pub(crate) mod text_records;
pub mod text_search;
pub mod transforms;
pub mod tuples;
pub mod type_identity_restoration;
pub(crate) mod type_records;
pub mod type_support;
pub mod value_restoration;
pub mod view;

use std::sync::Arc;
use uqa_core::memory::{Produced, ProductionControl};
pub use uqa_sql::catalog::resolution::{RelationLookupMode, RelationNameResolution};
mod analysis;
pub mod definition_revision;
pub mod graph;
pub mod graph_oids;
mod graph_reads;
pub mod namespaces;
mod prepared_dependencies;
mod production;
pub use production::{CatalogReadCapture, CatalogReadRoot};
mod read;
pub mod relation_names;
pub mod schema;
pub(crate) mod selection_work;
mod snapshot_read;

/// Immutable catalog inputs with optional query read attribution. This view cannot change definitions, coordinate DDL, publish caches, or recover the enclosing engine.
#[derive(Clone)]
pub struct CatalogReadView {
    snapshot: Arc<Produced<CatalogReadGeneration>>,
    graph_reads: Option<Arc<graph_reads::GraphCatalogRead>>,
    /// The owning session's catalog records, read only inside its retained statement transaction.
    prepared_catalog: Option<Arc<dyn uqa_storage::CatalogFacade>>,
    /// Physical system-catalog rows at the query's committed boundary and private root. Current name/authority inquiries continue to use definitions.
    physical_catalog: Option<Arc<PhysicalCatalogRows>>,
    large_object_pages: Option<(
        large_objects::PageSource,
        uqa_storage::read_control::StorageReadControl,
    )>,
    /// The exact positions of sequences whose durable records run ahead of the values handed out. They move without a catalog change, so they are read when a sequence's values are.
    sequence_positions: Option<Arc<crate::row_locks::RowLockManager>>,
    /// The committed value records of sequences, which also move without a catalog change. A sequence's state is read from them when no position covers it.
    latest_sequence_values: Option<Arc<dyn sequence::latest_values::LatestSequenceValues>>,
}

struct PhysicalCatalogRows {
    catalog: Arc<dyn uqa_storage::CatalogFacade>,
    control: Option<uqa_storage::read_control::StorageReadControl>,
}

/// Immutable definitions and the descriptors derived only from those definitions share one lifetime.
struct CatalogReadGeneration {
    snapshot: Arc<Produced<CatalogReadSnapshot>>,
    relation_descriptors: composite_type::relations::RelationDescriptorCache,
    range_descriptors: Option<Box<Produced<range_type::RangeDescriptors>>>,
    dependencies: projection::DependencyCatalogCache,
    referrers: foreign_keys::Referrers,
    index_relations: cache::CatalogDerivation<projection::IndexRelations>,
    constraint_definitions: cache::CatalogDerivation<projection::ConstraintDefinitions>,
    event_definitions: projection::EventDefinitions,
    routine_definitions: projection::RoutineDefinitions,
    alias_output: cache::CatalogDerivation<Arc<projection::RegtypeOutputCatalog>>,
}

impl std::ops::Deref for CatalogReadGeneration {
    type Target = CatalogReadSnapshot;

    fn deref(&self) -> &Self::Target {
        &self.snapshot
    }
}

/// Cached definitions have no session storage adapters. A graph overlay
/// carries a transaction snapshot and a charged generation carries a reader's
/// allowance. Both may be shared only while a live reader owns the generation.
pub struct CachedCatalogReadGeneration(GenerationReference);

enum GenerationReference {
    Shared(Arc<Produced<CatalogReadGeneration>>),
    Scoped(std::sync::Weak<Produced<CatalogReadGeneration>>),
}

impl CachedCatalogReadGeneration {
    pub fn read(&self, budget: Option<&uqa_core::memory::MemoryBudget>) -> Option<CatalogReadView> {
        let generation = match &self.0 {
            GenerationReference::Shared(generation) => Arc::clone(generation),
            GenerationReference::Scoped(generation) => generation.upgrade()?,
        };
        let matches = match budget {
            Some(memory) => generation.is_retained_by(memory),
            None => !generation.is_controlled(),
        };
        matches.then(|| CatalogReadView::from_generation(generation))
    }
}

/// Immutable catalog names and durable registries captured at one statement boundary.
#[derive(Clone)]
pub struct CatalogReadSnapshot {
    pub tables: uqa_core::memory::OwnedMap<uqa_core::RelationIdentity, CatalogTableSnapshot>,
    pub definitions: CatalogDefinitionSnapshot,
    /// A private graph namespace shares its immutable names and storage without copying the handle map.
    pub graph_overlay: Option<GraphCatalogOverlay>,
    /// The session's temporary namespace once its first temporary object created it.
    pub temporary_namespace: Option<uqa_sql::catalog::temporary_namespace::TemporaryNamespace>,
}

#[derive(Clone)]
pub struct GraphCatalogOverlay {
    pub names: Arc<std::collections::BTreeSet<String>>,
    pub store: Arc<uqa_graph::PersistentGraphStore>,
}

/// Immutable table-definition fields used by binding and catalog projection.
#[derive(Clone)]
pub struct CatalogTableSnapshot {
    pub dropped_attributes:
        SharedTableMetadata<Vec<uqa_sql::catalog::relation_attributes::DroppedAttribute>>,
    pub object_id: [u8; 16],
    /// The table's public OIDs, recorded or derived from its identity.
    pub catalog_oids: uqa_sql::catalog::relation_oids::RelationCatalogOids,
    pub row_type_array_name: SharedTableMetadata<Option<String>>,
    pub security: uqa_sql::catalog::table_metadata::SharedTableMetadata<
        crate::catalog::security::BoundTableSecurity,
    >,
    pub columns: SharedTableDefinition<Vec<uqa_sql::ast::ColumnDef>>,
    pub columns_declared: bool,
    pub checks: SharedTableDefinition<Vec<uqa_sql::ast::TableCheck>>,
    pub row_security: SharedTableDefinition<uqa_sql::catalog::row_security::TableRowSecurity>,
    pub storage_options: SharedTableMetadata<uqa_sql::schema::relation_options::TableOptions>,
    pub foreign_keys: SharedTableMetadata<Vec<uqa_sql::ast::ForeignKey>>,
    pub keys: SharedTableMetadata<Vec<uqa_sql::ast::TableKeyConstraint>>,
    pub hierarchy: SharedTableDefinition<uqa_sql::ast::TableHierarchy>,
    pub persistence: uqa_sql::ast::RelationPersistence,
}

/// Immutable state for one sequence selected through the statement's relation namespace.
#[derive(Clone)]
pub struct CatalogSequenceSnapshot {
    pub identity: uqa_core::catalog_identity::CatalogObjectIdentity,
    pub relation: uqa_core::RelationIdentity,
    pub state: crate::catalog::sequence::SequenceState,
    pub security: crate::catalog::security::SequenceSecurity,
}

pub type CatalogSequenceMetadata = (
    String,
    uqa_sql::ast::RelationPersistence,
    [u8; 16],
    security::SequenceSecurity,
);

pub use uqa_sql::catalog::resolution::RelationResolution;

/// Shared immutable definition maps captured from one catalog generation.
#[derive(Clone)]
pub struct CatalogDefinitionSnapshot {
    pub packages: crate::catalog::extensions::runtime::ExtensionRegistry,
    pub builtin_routine_security:
        RetainedValue<uqa_sql::catalog::security::builtin_routines::BuiltinRoutineSecurities>,
    pub foreign_tables: Arc<foreign::ForeignTables>,
    pub foreign_wrappers: RetainedValue<uqa_sql::catalog::foreign_wrapper::ForeignWrappers>,
    pub user_mappings: RetainedValue<uqa_sql::catalog::foreign_user_mapping::UserMappings>,
    pub foreign_servers: RetainedValue<uqa_sql::catalog::foreign_server::ForeignServers>,
    pub sql_user_functions: RetainedValue<uqa_sql::routines::registry::RoutineRegistry>,
    pub role_memberships: RetainedValue<RoleMemberships>,

    pub domains: RetainedValue<
        uqa_sql::catalog::type_definitions::TypeDefinitions<uqa_sql::catalog::domain::StoredDomain>,
    >,
    pub enums: RetainedValue<enum_type::EnumRegistry>,
    pub ranges: RetainedValue<range_type::RangeRegistry>,
    pub shells: RetainedValue<shell_type::ShellRegistry>,
    pub comments: RetainedValue<comments::CommentRegistry>,
    pub composites: RetainedValue<composite_type::CompositeRegistry>,
    pub graphs: RetainedValue<uqa_graph::GraphCatalog>,
    pub views: RetainedValue<uqa_sql::catalog::stored_view::ViewDefinitions>,
    pub catalog_indexes: RetainedValue<crate::catalog::index::registry::CatalogIndexes>,
    pub database_security: RetainedValue<uqa_sql::catalog::security::database::DatabaseAuthority>,
    pub default_acls: RetainedValue<uqa_sql::catalog::security::default_acl::DefaultACLs>,
    pub role_settings: RetainedValue<uqa_sql::catalog::roles::settings::RoleSettings>,
    pub parameter_grants: RetainedValue<uqa_sql::catalog::security::parameters::ParameterGrants>,
    pub security_labels: RetainedValue<uqa_sql::catalog::security_labels::SecurityLabels>,
    pub index_support:
        RetainedValue<uqa_sql::catalog::index::operator_families::declared::IndexSupport>,
    pub operators: RetainedValue<uqa_sql::catalog::operators::declared::Operators>,
    pub casts: RetainedValue<uqa_sql::catalog::casts::Casts>,
    pub transforms: RetainedValue<uqa_sql::catalog::transforms::Transforms>,
    pub event_triggers: RetainedValue<uqa_sql::catalog::events::EventTriggers>,
    pub statistics_objects: RetainedValue<uqa_sql::catalog::statistics::StatisticsObjects>,
    pub installed_extensions: RetainedValue<uqa_sql::catalog::extensions::InstalledExtensions>,
    pub model_instances: RetainedValue<uqa_sql::catalog::extensions::ModelInstances>,
    pub model_statistics: RetainedValue<uqa_sql::catalog::extensions::ModelStatistics>,
    pub initial_privileges: RetainedValue<uqa_sql::catalog::extensions::InitialPrivileges>,
    pub publications: RetainedValue<uqa_sql::catalog::publications::Publications>,
    pub subscriptions: RetainedValue<uqa_sql::catalog::subscriptions::Subscriptions>,
    pub replication_origins:
        RetainedValue<uqa_sql::catalog::replication_origins::ReplicationOrigins>,
    pub large_objects: RetainedValue<uqa_sql::catalog::security::large_objects::LargeObjects>,
    pub text_search_definitions:
        RetainedValue<uqa_sql::catalog::text_search::definitions::TextSearchDefinitions>,
    pub collation_definitions:
        RetainedValue<uqa_sql::catalog::collations::registry::CollationDefinitions>,
    pub schemas: RetainedValue<SchemaRegistry>,
    pub sequences: RetainedValue<sequence::registry::SequenceCatalog>,
    /// The OIDs graphs and their labels recorded when they were created, by graph name.
    pub graph_catalog_oids: RetainedValue<uqa_sql::catalog::graph_oids::GraphOidRegistry>,
    pub foreign_table_security:
        Arc<uqa_sql::catalog::security::foreign_tables::ForeignTableSecurities>,
    pub system_relation_security:
        RetainedValue<uqa_sql::catalog::security::system_relations::SystemRelationSecurities>,
    pub roles: RetainedValue<RoleDefinitions>,
    pub triggers: RetainedValue<uqa_sql::catalog::events::TriggerCatalog>,
    pub rules: RetainedValue<uqa_sql::catalog::events::RuleCatalog>,
}

impl uqa_sql::catalog::roles::RoleMembershipCatalog for CatalogDefinitionSnapshot {
    fn grants(&self) -> &RoleMemberships {
        &self.role_memberships
    }
    fn current_database(
        &self,
    ) -> Option<&uqa_sql::catalog::security::database::BoundDatabaseSecurity> {
        Some(&self.database_security)
    }
}

impl CatalogReadView {
    pub fn new(snapshot: CatalogReadSnapshot) -> Self {
        let control = ProductionControl::uncontrolled();
        Self::new_with_control(
            control
                .finish(snapshot, control.empty_reservation())
                .expect("ordinary catalog input"),
            &control,
        )
        .expect("ordinary catalog capture")
    }

    #[must_use]
    pub fn with_sequence_positions(
        mut self,
        positions: Arc<crate::row_locks::RowLockManager>,
    ) -> Self {
        self.sequence_positions = Some(positions);
        self
    }

    #[must_use]
    pub fn with_latest_sequence_values(
        mut self,
        values: Arc<dyn sequence::latest_values::LatestSequenceValues>,
    ) -> Self {
        self.latest_sequence_values = Some(values);
        self
    }
    #[must_use]
    pub fn with_prepared_catalog(mut self, catalog: Arc<dyn uqa_storage::CatalogFacade>) -> Self {
        self.prepared_catalog = Some(catalog);
        self
    }

    pub fn snapshot(&self) -> &CatalogReadSnapshot {
        &self.snapshot
    }

    #[must_use]
    pub fn with_physical_catalog(mut self, catalog: Arc<dyn uqa_storage::CatalogFacade>) -> Self {
        self.physical_catalog = Some(Arc::new(PhysicalCatalogRows {
            catalog,
            control: None,
        }));
        self
    }

    #[must_use]
    pub fn with_retained_physical_catalog(
        mut self,
        catalog: Arc<dyn uqa_storage::CatalogFacade>,
        control: uqa_storage::read_control::StorageReadControl,
    ) -> Self {
        self.physical_catalog = Some(Arc::new(PhysicalCatalogRows {
            catalog,
            control: Some(control),
        }));
        self
    }

    pub fn has_physical_catalog(&self) -> bool {
        self.physical_catalog.is_some()
    }

    #[must_use]
    pub fn with_large_object_pages(
        mut self,
        source: large_objects::PageSource,
        control: uqa_storage::read_control::StorageReadControl,
    ) -> Self {
        self.large_object_pages = Some((source, control));
        self
    }

    pub fn has_large_object_pages(&self) -> bool {
        self.large_object_pages.is_some()
    }

    pub fn large_object_page_store(&self, oid: u32) -> Option<Arc<dyn uqa_storage::DocumentStore>> {
        self.large_object_pages.as_ref()?.0.store(oid)
    }
}

pub mod activity;
pub mod backend_memory;

pub mod cache;
pub mod context;
pub mod index;
pub mod projection;
pub mod services;

pub mod sequence_introspection;

#[cfg(test)]
pub(crate) mod test_support;

pub mod notices;

/// Borrow the UTF-8 prefix that fits in a NUL-terminated catalog display buffer.
fn display_buffer_text(text: &str, buffer_bytes: usize) -> &str {
    let mut end = text.len().min(buffer_bytes.saturating_sub(1));
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
