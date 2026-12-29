//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ownership boundaries for storage, catalog, session, runtime, and epochs.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use uqa_sql::catalog::roles::settings::{CapturedRoleSettings, RoleSettings};
use uqa_sql::catalog::roles::{RoleDefinitions, RoleMemberships};
use uqa_sql::catalog::security::database::{CapturedDatabaseAuthority, DatabaseAuthority};
use uqa_sql::catalog::security::large_objects::{CapturedLargeObjects, LargeObjects};
use uqa_sql::catalog::security::parameters::{CapturedParameterGrants, ParameterGrants};
use uqa_sql::catalog::security::schema_registry::SchemaRegistry;
use uqa_sql::catalog::security_labels::{CapturedSecurityLabels, SecurityLabels};
use uqa_sql::catalog::{
    casts::{CapturedCasts, Casts},
    collations::registry::{CapturedCollationDefinitions, CollationDefinitions},
    events::{CapturedEventTriggers, EventTriggers, RuleCatalog, StoredTrigger, TriggerCatalog},
    extensions::{CapturedExtensions, InstalledExtensions},
    extensions::{CapturedInitialPrivileges, InitialPrivileges},
    extensions::{CapturedModelInstances, ModelInstances},
    extensions::{CapturedModelStatistics, ModelStatistics},
    index::operator_families::declared::{CapturedIndexSupport, IndexSupport},
    operators::declared::{CapturedOperators, Operators},
    publications::{CapturedPublications, Publications},
    replication_origins::{CapturedReplicationOrigins, ReplicationOrigins},
    statistics::{CapturedStatisticsObjects, StatisticsObjects},
    subscriptions::{CapturedSubscriptions, Subscriptions},
    text_search::definitions::{CapturedTextSearchDefinitions, TextSearchDefinitions},
    transforms::{CapturedTransforms, Transforms},
    type_definitions::{CapturedTypeDefinitions, TypeDefinitions},
};
use uqa_storage::large_object::{CapturedLargeObjectPages, MemoryLargeObjectPages};

use parking_lot::{Mutex, ReentrantMutex, RwLock};

mod catalog_capture;
mod catalog_cell;
mod generation_sources;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(crate) use generation_sources::SnapshotCut;
pub(crate) use generation_sources::{PreparedCatalogs, SnapshotSources};
mod resource_capture;
mod session_namespace;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(crate) use session_namespace::SessionNamespace;
mod table_generation;
pub(crate) use table_generation::{HeapReplacement, TableGeneration};
mod table_assembly;
mod tuple_versions;
pub(crate) use tuple_versions::TableTupleVersions;
mod table_capture;
mod table_catalog;
pub(crate) use table_assembly::TableContents;
mod table_definition;
pub(crate) use table_definition::{
    publication_error as table_publication_error, TableDefinitionCell, TableDefinitionWrite,
};
mod table_metadata;
pub(crate) use table_metadata::TableMetadataCell;
mod table_membership;
pub(crate) use catalog_cell::{CatalogCell, CatalogSnapshot};
pub(crate) type MemoryGraphCatalog =
    CatalogCell<uqa_graph::GraphCatalog, uqa_graph::CapturedGraphCatalog>;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(crate) use table_membership::CapturedTable;
pub(crate) use table_membership::PersistentTableRegistrySnapshot;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(crate) use table_membership::TableRegistryInput;
pub(crate) use table_membership::{MembershipSnapshot, SnapshotTableSources, TableRegistry};
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(crate) use table_membership::{SnapshotTableCut, SnapshotTableExpressions};
pub(crate) use table_membership::{TableCatalogRevision, TableRegistryMap};
pub(crate) use uqa_core::memory::RetainedValue as CatalogGeneration;
mod session_state_lock;
pub(crate) use session_state_lock::{message_level, SessionStateLock, SessionStateWriteGuard};

use super::{
    BayesianBM25Params, CommandMutationOverlay, RelationIdentity, TableFieldAnalyzerRegistry,
    TransactionFrame,
};

pub(super) struct StorageContext {
    pub(super) tables: Arc<TableRegistry>,
    pub(super) memory_capture: Option<uqa_storage::memory_capture::MemoryCaptureRegistry>,
    pub(super) memory_identity: Option<Arc<Mutex<Option<uqa_storage::mvcc::DatabaseId>>>>,
    pub(super) memory_prepared: Option<Arc<RwLock<uqa_storage::two_phase::MemoryJournal>>>,
    pub(super) memory_origin_log:
        Option<Arc<RwLock<uqa_storage::replication_log::ReplicationImage>>>,
    pub(super) memory_multi_xacts: Option<Arc<uqa_storage::mvcc::MemoryMultiXactStore>>,
    pub(super) catalog: Option<Arc<dyn uqa_storage::CatalogFacade>>,
    pub(super) backend: Option<Arc<dyn uqa_storage::PersistentStorageBackend>>,
    pub(super) provider: Option<Arc<dyn uqa_storage::PersistentStorageProvider>>,
    /// Autocommit reads used to reserve identities beyond a pinned snapshot.
    pub(super) committed_identity_reader: Mutex<Option<uqa_storage::PersistentStorageSession>>,
}

pub(crate) use uqa_execution::catalog::security::{
    BoundSchemaSecurity, BoundSequenceSecurity, BoundTableSecurity,
};

impl StorageContext {
    /// Sessions of the same memory database share one lazily issued identity.
    pub(super) fn memory_database_id(
        &self,
    ) -> uqa_storage::backup::BackupResult<uqa_storage::mvcc::DatabaseId> {
        let mut slot = self
            .memory_identity
            .as_ref()
            .expect("memory database")
            .lock();
        if let Some(database) = *slot {
            return Ok(database);
        }
        let database = uqa_storage::mvcc::DatabaseId::from_bytes(
            uqa_storage::backup::SnapshotId::new()?.as_bytes(),
        );
        *slot = Some(database);
        Ok(database)
    }

    pub(super) fn origin_store(
        &self,
    ) -> uqa_execution::catalog::replication_origins::progress::Store<'_> {
        use uqa_execution::catalog::replication_origins::progress::Store;
        match self.backend.as_deref() {
            Some(backend) => Store::Persistent(backend),
            None => Store::Memory(
                self.memory_origin_log
                    .as_deref()
                    .expect("memory origin state"),
            ),
        }
    }

    pub(super) fn memory() -> Self {
        let registry = uqa_storage::memory_capture::MemoryCaptureRegistry::new();
        Self {
            tables: Arc::new(
                table_membership::TableRegistry::memory(&registry)
                    .expect("fresh memory capture domain"),
            ),
            memory_capture: Some(registry),
            memory_identity: Some(Arc::new(Mutex::new(None))),
            memory_prepared: Some(Arc::default()),
            memory_origin_log: Some(Arc::default()),
            memory_multi_xacts: Some(Arc::new(uqa_storage::mvcc::MemoryMultiXactStore::new(
                &uqa_core::memory::MemoryBudget::new(usize::MAX),
            ))),
            catalog: None,
            backend: None,
            provider: None,
            committed_identity_reader: Mutex::new(None),
        }
    }

    pub(super) fn persistent(
        catalog: Arc<dyn uqa_storage::CatalogFacade>,
        backend: Arc<dyn uqa_storage::PersistentStorageBackend>,
        provider: Option<Arc<dyn uqa_storage::PersistentStorageProvider>>,
    ) -> Self {
        Self {
            tables: Arc::new(table_membership::TableRegistry::persistent()),
            memory_capture: None,
            memory_identity: None,
            memory_prepared: None,
            memory_origin_log: None,
            memory_multi_xacts: None,
            catalog: Some(catalog),
            backend: Some(backend),
            provider,
            committed_identity_reader: Mutex::new(None),
        }
    }

    pub(super) fn shared_from(source: &Self) -> Self {
        Self {
            tables: Arc::clone(&source.tables),
            memory_capture: source.memory_capture.clone(),
            memory_identity: source.memory_identity.clone(),
            memory_prepared: source.memory_prepared.clone(),
            memory_origin_log: source.memory_origin_log.clone(),
            memory_multi_xacts: source.memory_multi_xacts.clone(),
            catalog: source.catalog.clone(),
            backend: source.backend.clone(),
            provider: source.provider.clone(),
            committed_identity_reader: Mutex::new(None),
        }
    }

    pub(super) fn table_capture_registry(
        &self,
        persistence: uqa_sql::ast::RelationPersistence,
    ) -> Option<&uqa_storage::memory_capture::MemoryCaptureRegistry> {
        self.memory_capture
            .as_ref()
            .filter(|_| persistence != uqa_sql::ast::RelationPersistence::Temporary)
    }

    pub(super) fn memory_vector_indexes(
        &self,
        persistence: uqa_sql::ast::RelationPersistence,
    ) -> uqa_storage::vector_index::VectorIndexes {
        use uqa_storage::vector_index::VectorIndexes;
        self.table_capture_registry(persistence)
            .map_or_else(VectorIndexes::default, VectorIndexes::memory)
    }

    pub(super) fn memory_value_indexes(
        &self,
        persistence: uqa_sql::ast::RelationPersistence,
    ) -> uqa_execution::catalog::index::value::ValueIndexes {
        use uqa_execution::catalog::index::value::ValueIndexes;
        self.table_capture_registry(persistence)
            .map_or_else(ValueIndexes::default, ValueIndexes::memory)
    }
}

pub(crate) use uqa_execution::catalog::view::{StoredView, StoredViewKind};

pub(super) struct DurableCatalogState {
    pub(super) view_revision: Arc<AtomicU64>,
    pub(super) domains: CatalogCell<
        TypeDefinitions<super::domains::StoredDomain>,
        CapturedTypeDefinitions<super::domains::StoredDomain>,
    >,
    pub(super) enums: CatalogCell<
        uqa_execution::catalog::enum_type::EnumRegistry,
        CapturedTypeDefinitions<uqa_sql::catalog::enum_type::StoredEnum>,
    >,
    pub(super) ranges: CatalogCell<
        uqa_execution::catalog::range_type::RangeRegistry,
        CapturedTypeDefinitions<uqa_sql::catalog::range_type::StoredRange>,
    >,
    pub(super) shells: CatalogCell<
        uqa_execution::catalog::shell_type::ShellRegistry,
        CapturedTypeDefinitions<uqa_sql::catalog::shell_type::StoredShellType>,
    >,
    pub(super) comments: CatalogCell<
        uqa_execution::catalog::comments::CommentRegistry,
        uqa_execution::catalog::comments::CapturedComments,
    >,
    pub(super) composites: CatalogCell<
        uqa_execution::catalog::composite_type::CompositeRegistry,
        CapturedTypeDefinitions<uqa_sql::catalog::composite_type::StoredComposite>,
    >,
    pub(super) graphs: CatalogCell<uqa_graph::GraphCatalog, uqa_graph::CapturedGraphCatalog>,
    pub(super) models: CatalogCell<
        uqa_ml::model_catalog::ModelCatalog,
        uqa_ml::model_catalog::CapturedModelCatalog,
    >,
    pub(super) scoring_params: CatalogCell<
        uqa_storage::catalog::scoring_params::ScoringParameters,
        uqa_storage::catalog::scoring_params::CapturedScoringParameters,
    >,
    pub(super) views: CatalogCell<
        uqa_sql::catalog::stored_view::ViewDefinitions,
        uqa_sql::catalog::stored_view::CapturedViewDefinitions,
    >,
    pub(super) catalog_indexes: CatalogCell<
        uqa_execution::catalog::index::registry::CatalogIndexes,
        uqa_execution::catalog::index::registry::CapturedCatalogIndexes,
    >,
    pub(super) database_security: CatalogCell<DatabaseAuthority, CapturedDatabaseAuthority>,
    pub(super) role_settings: CatalogCell<RoleSettings, CapturedRoleSettings>,
    pub(super) parameter_grants: CatalogCell<ParameterGrants, CapturedParameterGrants>,
    pub(super) security_labels: CatalogCell<SecurityLabels, CapturedSecurityLabels>,
    pub(super) index_support: CatalogCell<IndexSupport, CapturedIndexSupport>,
    pub(super) operators: CatalogCell<Operators, CapturedOperators>,
    pub(super) casts: CatalogCell<Casts, CapturedCasts>,
    pub(super) transforms: CatalogCell<Transforms, CapturedTransforms>,
    pub(super) event_triggers: CatalogCell<EventTriggers, CapturedEventTriggers>,
    pub(super) statistics_objects: CatalogCell<StatisticsObjects, CapturedStatisticsObjects>,
    pub(super) installed_extensions: CatalogCell<InstalledExtensions, CapturedExtensions>,
    pub(super) model_instances: CatalogCell<ModelInstances, CapturedModelInstances>,
    pub(super) model_statistics: CatalogCell<ModelStatistics, CapturedModelStatistics>,
    pub(super) initial_privileges: CatalogCell<InitialPrivileges, CapturedInitialPrivileges>,
    pub(super) publications: CatalogCell<Publications, CapturedPublications>,
    pub(super) subscriptions: CatalogCell<Subscriptions, CapturedSubscriptions>,
    pub(super) replication_origins: CatalogCell<ReplicationOrigins, CapturedReplicationOrigins>,
    pub(super) large_objects: CatalogCell<LargeObjects, CapturedLargeObjects>,
    pub(super) model_records: CatalogCell<
        uqa_storage::model_records::MemoryModelRecords,
        uqa_storage::model_records::CapturedModelRecords,
    >,
    pub(super) large_object_pages: CatalogCell<MemoryLargeObjectPages, CapturedLargeObjectPages>,
    pub(super) text_search_definitions:
        CatalogCell<TextSearchDefinitions, CapturedTextSearchDefinitions>,
    pub(super) collation_definitions:
        CatalogCell<CollationDefinitions, CapturedCollationDefinitions>,
    pub(super) default_acls: CatalogCell<
        uqa_sql::catalog::security::default_acl::DefaultACLs,
        uqa_sql::catalog::security::default_acl::CapturedDefaultACLs,
    >,
    pub(super) schemas: CatalogCell<
        SchemaRegistry,
        uqa_sql::catalog::security::schema_registry::CapturedSchemaRegistry,
    >,
    pub(super) path_indexes:
        CatalogCell<uqa_graph::PathIndexCatalog, uqa_graph::CapturedPathIndexes>,
    pub(super) sequences: CatalogCell<
        uqa_execution::catalog::sequence::registry::SequenceCatalog,
        uqa_execution::catalog::sequence::registry::CapturedSequenceCatalog,
    >,
    /// The OIDs graphs and their labels recorded when they were created, by graph name.
    pub(super) graph_catalog_oids: CatalogCell<
        uqa_sql::catalog::graph_oids::GraphOidRegistry,
        uqa_sql::catalog::graph_oids::CapturedGraphOidRegistry,
    >,
    pub(super) named_analyzers: CatalogCell<
        uqa_storage::analyzer_catalog::AnalyzerCatalog,
        uqa_storage::analyzer_catalog::CapturedAnalyzers,
    >,
    pub(super) table_field_analyzers: CatalogCell<
        TableFieldAnalyzerRegistry,
        uqa_storage::analyzer_binding::registry::CapturedFieldAnalyzers,
    >,
    pub(super) foreign_wrappers: CatalogCell<
        uqa_sql::catalog::foreign_wrapper::ForeignWrappers,
        uqa_sql::catalog::foreign_wrapper::CapturedForeignWrappers,
    >,
    pub(super) user_mappings: CatalogCell<
        uqa_sql::catalog::foreign_user_mapping::UserMappings,
        uqa_sql::catalog::foreign_user_mapping::CapturedUserMappings,
    >,
    pub(super) foreign_servers: CatalogCell<
        uqa_sql::catalog::foreign_server::ForeignServers,
        uqa_sql::catalog::foreign_server::CapturedForeignServers,
    >,
    pub(super) foreign_catalog: CatalogCell<
        uqa_execution::catalog::foreign::ForeignCatalog,
        uqa_execution::catalog::foreign::registry::CapturedForeignCatalog,
    >,
    pub(super) builtin_routine_security: CatalogCell<
        uqa_sql::catalog::security::builtin_routines::BuiltinRoutineSecurities,
        uqa_sql::catalog::security::builtin_routines::CapturedBuiltinRoutineSecurities,
    >,
    pub(super) system_relation_security: CatalogCell<
        uqa_sql::catalog::security::system_relations::SystemRelationSecurities,
        uqa_sql::catalog::security::system_relations::CapturedSystemRelationSecurities,
    >,
    pub(super) sql_user_functions: CatalogCell<
        uqa_sql::routines::registry::RoutineRegistry,
        uqa_sql::routines::registry::CapturedRoutines,
    >,
    pub(super) roles:
        CatalogCell<RoleDefinitions, uqa_sql::catalog::roles::CapturedRoleDefinitions>,
    pub(super) role_memberships:
        CatalogCell<RoleMemberships, uqa_sql::catalog::roles::CapturedRoleMemberships>,
    pub(super) triggers:
        CatalogCell<TriggerCatalog, uqa_sql::catalog::events::CapturedEventCatalog<StoredTrigger>>,
    pub(super) rules: CatalogCell<
        RuleCatalog,
        uqa_sql::catalog::events::CapturedEventCatalog<uqa_sql::catalog::events::StoredRule>,
    >,
}

#[derive(Clone)]
pub(super) struct DurableCatalogSnapshot {
    pub(super) domains: CatalogGeneration<TypeDefinitions<super::domains::StoredDomain>>,
    pub(super) enums: CatalogGeneration<uqa_execution::catalog::enum_type::EnumRegistry>,
    pub(super) ranges: CatalogGeneration<uqa_execution::catalog::range_type::RangeRegistry>,
    pub(super) shells: CatalogGeneration<uqa_execution::catalog::shell_type::ShellRegistry>,
    pub(super) comments: CatalogGeneration<uqa_execution::catalog::comments::CommentRegistry>,
    pub(super) composites:
        CatalogGeneration<uqa_execution::catalog::composite_type::CompositeRegistry>,
    pub(super) graphs: CatalogGeneration<uqa_graph::GraphCatalog>,
    pub(super) models: CatalogGeneration<uqa_ml::model_catalog::ModelCatalog>,
    pub(super) scoring_params:
        CatalogGeneration<uqa_storage::catalog::scoring_params::ScoringParameters>,
    pub(super) views: CatalogGeneration<uqa_sql::catalog::stored_view::ViewDefinitions>,
    pub(super) catalog_indexes:
        CatalogGeneration<uqa_execution::catalog::index::registry::CatalogIndexes>,
    pub(super) database_security: CatalogGeneration<DatabaseAuthority>,
    pub(super) role_settings: CatalogGeneration<RoleSettings>,
    pub(super) parameter_grants: CatalogGeneration<ParameterGrants>,
    pub(super) security_labels: CatalogGeneration<SecurityLabels>,
    pub(super) index_support: CatalogGeneration<IndexSupport>,
    pub(super) operators: CatalogGeneration<Operators>,
    pub(super) casts: CatalogGeneration<Casts>,
    pub(super) transforms: CatalogGeneration<Transforms>,
    pub(super) event_triggers: CatalogGeneration<EventTriggers>,
    pub(super) statistics_objects: CatalogGeneration<StatisticsObjects>,
    pub(super) installed_extensions: CatalogGeneration<InstalledExtensions>,
    pub(super) model_instances: CatalogGeneration<ModelInstances>,
    pub(super) model_statistics: CatalogGeneration<ModelStatistics>,
    pub(super) initial_privileges: CatalogGeneration<InitialPrivileges>,
    pub(super) publications: CatalogGeneration<Publications>,
    pub(super) subscriptions: CatalogGeneration<Subscriptions>,
    pub(super) replication_origins: CatalogGeneration<ReplicationOrigins>,
    pub(super) large_objects: CatalogGeneration<LargeObjects>,
    pub(super) model_records: CatalogGeneration<uqa_storage::model_records::MemoryModelRecords>,
    pub(super) large_object_pages: CatalogGeneration<MemoryLargeObjectPages>,
    pub(super) text_search_definitions: CatalogGeneration<TextSearchDefinitions>,
    pub(super) collation_definitions: CatalogGeneration<CollationDefinitions>,
    pub(super) default_acls:
        CatalogGeneration<uqa_sql::catalog::security::default_acl::DefaultACLs>,
    pub(super) schemas: CatalogGeneration<SchemaRegistry>,
    pub(super) path_indexes: CatalogGeneration<uqa_graph::PathIndexCatalog>,
    pub(super) sequences:
        CatalogGeneration<uqa_execution::catalog::sequence::registry::SequenceCatalog>,
    pub(super) graph_catalog_oids:
        CatalogGeneration<uqa_sql::catalog::graph_oids::GraphOidRegistry>,
    pub(super) named_analyzers: CatalogGeneration<uqa_storage::analyzer_catalog::AnalyzerCatalog>,
    pub(super) table_field_analyzers: CatalogGeneration<TableFieldAnalyzerRegistry>,
    pub(super) foreign_wrappers:
        CatalogGeneration<uqa_sql::catalog::foreign_wrapper::ForeignWrappers>,
    pub(super) user_mappings:
        CatalogGeneration<uqa_sql::catalog::foreign_user_mapping::UserMappings>,
    pub(super) foreign_servers: CatalogGeneration<uqa_sql::catalog::foreign_server::ForeignServers>,
    pub(super) foreign_catalog: CatalogGeneration<uqa_execution::catalog::foreign::ForeignCatalog>,
    pub(super) builtin_routine_security:
        CatalogGeneration<uqa_sql::catalog::security::builtin_routines::BuiltinRoutineSecurities>,
    pub(super) system_relation_security:
        CatalogGeneration<uqa_sql::catalog::security::system_relations::SystemRelationSecurities>,
    pub(super) sql_user_functions: CatalogGeneration<uqa_sql::routines::registry::RoutineRegistry>,
    pub(super) roles: CatalogGeneration<RoleDefinitions>,
    pub(super) role_memberships: CatalogGeneration<RoleMemberships>,
    pub(super) triggers: CatalogGeneration<TriggerCatalog>,
    pub(super) rules: CatalogGeneration<RuleCatalog>,
}

impl DurableCatalogState {
    pub(super) fn new() -> Self {
        Self {
            view_revision: Arc::new(AtomicU64::new(0)),
            domains: CatalogCell::new(TypeDefinitions::new()),
            enums: CatalogCell::new(TypeDefinitions::new()),
            ranges: CatalogCell::new(TypeDefinitions::new()),
            shells: CatalogCell::new(TypeDefinitions::new()),
            comments: CatalogCell::new(uqa_execution::catalog::comments::CommentRegistry::new()),
            composites: CatalogCell::new(TypeDefinitions::new()),
            graphs: CatalogCell::new(uqa_graph::GraphCatalog::default()),
            models: CatalogCell::new(uqa_ml::model_catalog::ModelCatalog::default()),
            scoring_params: CatalogCell::new(
                uqa_storage::catalog::scoring_params::ScoringParameters::default(),
            ),
            views: CatalogCell::new(uqa_sql::catalog::stored_view::ViewDefinitions::new()),
            catalog_indexes: CatalogCell::new(
                uqa_execution::catalog::index::registry::CatalogIndexes::default(),
            ),
            database_security: CatalogCell::new(DatabaseAuthority::bootstrap()),
            role_settings: CatalogCell::new(RoleSettings::new()),
            parameter_grants: CatalogCell::new(ParameterGrants::new()),
            security_labels: CatalogCell::new(SecurityLabels::new()),
            index_support: CatalogCell::new(IndexSupport::new()),
            operators: CatalogCell::new(Operators::new()),
            casts: CatalogCell::new(Casts::new()),
            transforms: CatalogCell::new(Transforms::new()),
            event_triggers: CatalogCell::new(EventTriggers::new()),
            statistics_objects: CatalogCell::new(StatisticsObjects::new()),
            installed_extensions: CatalogCell::new(InstalledExtensions::new()),
            model_instances: CatalogCell::new(ModelInstances::new()),
            model_statistics: CatalogCell::new(ModelStatistics::new()),
            initial_privileges: CatalogCell::new(InitialPrivileges::new()),
            publications: CatalogCell::new(Publications::new()),
            subscriptions: CatalogCell::new(Subscriptions::new()),
            replication_origins: CatalogCell::new(ReplicationOrigins::new()),
            large_objects: CatalogCell::new(LargeObjects::new()),
            model_records: CatalogCell::new(
                uqa_storage::model_records::MemoryModelRecords::default(),
            ),
            large_object_pages: CatalogCell::new(MemoryLargeObjectPages::default()),
            text_search_definitions: CatalogCell::new(TextSearchDefinitions::new()),
            collation_definitions: CatalogCell::new(CollationDefinitions::new()),
            default_acls: CatalogCell::new(
                uqa_sql::catalog::security::default_acl::DefaultACLs::new(),
            ),
            schemas: CatalogCell::new(BoundSchemaSecurity::initial_catalog()),
            path_indexes: CatalogCell::new(uqa_graph::PathIndexCatalog::default()),
            sequences: CatalogCell::new(
                uqa_execution::catalog::sequence::registry::SequenceCatalog::default(),
            ),
            graph_catalog_oids: CatalogCell::new(
                uqa_sql::catalog::graph_oids::GraphOidRegistry::new(),
            ),
            named_analyzers: CatalogCell::new(
                uqa_storage::analyzer_catalog::AnalyzerCatalog::default(),
            ),
            table_field_analyzers: CatalogCell::new(TableFieldAnalyzerRegistry::default()),
            foreign_wrappers: CatalogCell::new(uqa_sql::catalog::foreign_wrapper::native_wrappers()),
            user_mappings: CatalogCell::new(
                uqa_sql::catalog::foreign_user_mapping::UserMappings::new(),
            ),
            foreign_servers: CatalogCell::new(
                uqa_sql::catalog::foreign_server::ForeignServers::new(),
            ),
            foreign_catalog: CatalogCell::new(
                uqa_execution::catalog::foreign::ForeignCatalog::default(),
            ),
            builtin_routine_security: CatalogCell::new(
                uqa_sql::catalog::security::builtin_routines::BuiltinRoutineSecurities::new(),
            ),
            system_relation_security: CatalogCell::new(
                uqa_sql::catalog::security::system_relations::SystemRelationSecurities::new(),
            ),
            sql_user_functions: CatalogCell::new(
                uqa_sql::routines::registry::RoutineRegistry::new(),
            ),
            roles: CatalogCell::new(RoleDefinitions::initial_catalog()),
            role_memberships: CatalogCell::new(RoleMemberships::initial_catalog()),
            triggers: CatalogCell::new(TriggerCatalog::new()),
            rules: CatalogCell::new(RuleCatalog::new()),
        }
    }

    /// Publish the installed definition cells under one revision, including restored and transaction-private writes that precede a catalog epoch.
    pub(super) fn into_shared(self) -> Arc<Self> {
        self.foreign_catalog
            .track_view_revision(&self.view_revision);
        self.foreign_wrappers
            .track_view_revision(&self.view_revision);
        self.foreign_servers
            .track_view_revision(&self.view_revision);
        self.user_mappings.track_view_revision(&self.view_revision);
        self.sql_user_functions
            .track_view_revision(&self.view_revision);
        self.role_memberships
            .track_view_revision(&self.view_revision);
        self.domains.track_view_revision(&self.view_revision);
        self.enums.track_view_revision(&self.view_revision);
        self.ranges.track_view_revision(&self.view_revision);
        self.shells.track_view_revision(&self.view_revision);
        self.comments.track_view_revision(&self.view_revision);
        self.composites.track_view_revision(&self.view_revision);
        self.graphs.track_view_revision(&self.view_revision);
        self.views.track_view_revision(&self.view_revision);
        self.catalog_indexes
            .track_view_revision(&self.view_revision);
        self.database_security
            .track_view_revision(&self.view_revision);
        self.default_acls.track_view_revision(&self.view_revision);
        self.role_settings.track_view_revision(&self.view_revision);
        self.parameter_grants
            .track_view_revision(&self.view_revision);
        self.security_labels
            .track_view_revision(&self.view_revision);
        self.index_support.track_view_revision(&self.view_revision);
        self.operators.track_view_revision(&self.view_revision);
        self.casts.track_view_revision(&self.view_revision);
        self.transforms.track_view_revision(&self.view_revision);
        self.event_triggers.track_view_revision(&self.view_revision);
        self.statistics_objects
            .track_view_revision(&self.view_revision);
        self.installed_extensions
            .track_view_revision(&self.view_revision);
        self.model_instances
            .track_view_revision(&self.view_revision);
        self.model_statistics
            .track_view_revision(&self.view_revision);
        self.initial_privileges
            .track_view_revision(&self.view_revision);
        self.publications.track_view_revision(&self.view_revision);
        self.subscriptions.track_view_revision(&self.view_revision);
        self.replication_origins
            .track_view_revision(&self.view_revision);
        self.large_objects.track_view_revision(&self.view_revision);
        self.text_search_definitions
            .track_view_revision(&self.view_revision);
        self.collation_definitions
            .track_view_revision(&self.view_revision);
        self.schemas.track_view_revision(&self.view_revision);
        self.sequences.track_view_revision(&self.view_revision);
        self.graph_catalog_oids
            .track_view_revision(&self.view_revision);
        self.builtin_routine_security
            .track_view_revision(&self.view_revision);
        self.system_relation_security
            .track_view_revision(&self.view_revision);
        self.roles.track_view_revision(&self.view_revision);
        self.triggers.track_view_revision(&self.view_revision);
        self.rules.track_view_revision(&self.view_revision);
        Arc::new(self)
    }

    /// Capture durable registries in the transaction coordinator's canonical lock order.
    pub(super) fn snapshot(&self) -> DurableCatalogSnapshot {
        DurableCatalogSnapshot {
            domains: self.domains.snapshot(),
            enums: self.enums.snapshot(),
            ranges: self.ranges.snapshot(),
            shells: self.shells.snapshot(),
            comments: self.comments.snapshot(),
            composites: self.composites.snapshot(),
            graphs: self.graphs.snapshot(),
            models: self.models.snapshot(),
            scoring_params: self.scoring_params.snapshot(),
            views: self.views.snapshot(),
            catalog_indexes: self.catalog_indexes.snapshot(),
            database_security: self.database_security.snapshot(),
            default_acls: self.default_acls.snapshot(),
            role_settings: self.role_settings.snapshot(),
            parameter_grants: self.parameter_grants.snapshot(),
            security_labels: self.security_labels.snapshot(),
            index_support: self.index_support.snapshot(),
            operators: self.operators.snapshot(),
            casts: self.casts.snapshot(),
            transforms: self.transforms.snapshot(),
            event_triggers: self.event_triggers.snapshot(),
            statistics_objects: self.statistics_objects.snapshot(),
            installed_extensions: self.installed_extensions.snapshot(),
            model_instances: self.model_instances.snapshot(),
            model_statistics: self.model_statistics.snapshot(),
            initial_privileges: self.initial_privileges.snapshot(),
            publications: self.publications.snapshot(),
            subscriptions: self.subscriptions.snapshot(),
            replication_origins: self.replication_origins.snapshot(),
            large_objects: self.large_objects.snapshot(),
            model_records: self.model_records.snapshot(),
            large_object_pages: self.large_object_pages.snapshot(),
            text_search_definitions: self.text_search_definitions.snapshot(),
            collation_definitions: self.collation_definitions.snapshot(),
            schemas: self.schemas.snapshot(),
            path_indexes: self.path_indexes.snapshot(),
            sequences: self.sequences.snapshot(),
            graph_catalog_oids: self.graph_catalog_oids.snapshot(),
            named_analyzers: self.named_analyzers.snapshot(),
            table_field_analyzers: self.table_field_analyzers.snapshot(),
            foreign_wrappers: self.foreign_wrappers.snapshot(),
            foreign_servers: self.foreign_servers.snapshot(),
            user_mappings: self.user_mappings.snapshot(),
            foreign_catalog: self.foreign_catalog.snapshot(),
            builtin_routine_security: self.builtin_routine_security.snapshot(),
            system_relation_security: self.system_relation_security.snapshot(),
            sql_user_functions: self.sql_user_functions.snapshot(),
            roles: self.roles.snapshot(),
            role_memberships: self.role_memberships.snapshot(),
            triggers: self.triggers.snapshot(),
            rules: self.rules.snapshot(),
        }
    }

    /// Restore shared immutable values in the transaction coordinator's lock order.
    pub(super) fn restore(&self, snapshot: &DurableCatalogSnapshot) {
        self.restore_with_graphs(snapshot, &snapshot.graphs);
    }

    pub(super) fn restore_with_graphs(
        &self,
        snapshot: &DurableCatalogSnapshot,
        graphs: &CatalogGeneration<uqa_graph::GraphCatalog>,
    ) {
        self.graphs.restore(graphs);
        self.models.restore(&snapshot.models);
        self.scoring_params.restore(&snapshot.scoring_params);
        self.views.restore(&snapshot.views);
        self.catalog_indexes.restore(&snapshot.catalog_indexes);
        self.database_security.restore(&snapshot.database_security);
        self.default_acls.restore(&snapshot.default_acls);
        self.role_settings.restore(&snapshot.role_settings);
        self.parameter_grants.restore(&snapshot.parameter_grants);
        self.security_labels.restore(&snapshot.security_labels);
        self.index_support.restore(&snapshot.index_support);
        self.operators.restore(&snapshot.operators);
        self.casts.restore(&snapshot.casts);
        self.transforms.restore(&snapshot.transforms);
        self.event_triggers.restore(&snapshot.event_triggers);
        self.statistics_objects
            .restore(&snapshot.statistics_objects);
        self.installed_extensions
            .restore(&snapshot.installed_extensions);
        self.model_instances.restore(&snapshot.model_instances);
        self.model_statistics.restore(&snapshot.model_statistics);
        self.initial_privileges
            .restore(&snapshot.initial_privileges);
        self.publications.restore(&snapshot.publications);
        self.subscriptions.restore(&snapshot.subscriptions);
        self.replication_origins
            .restore(&snapshot.replication_origins);
        self.large_objects.restore(&snapshot.large_objects);
        self.model_records.restore(&snapshot.model_records);
        self.large_object_pages
            .restore(&snapshot.large_object_pages);
        self.text_search_definitions
            .restore(&snapshot.text_search_definitions);
        self.collation_definitions
            .restore(&snapshot.collation_definitions);
        self.schemas.restore(&snapshot.schemas);
        self.path_indexes.restore(&snapshot.path_indexes);
        self.sequences.restore(&snapshot.sequences);
        self.graph_catalog_oids
            .restore(&snapshot.graph_catalog_oids);
        self.named_analyzers.restore(&snapshot.named_analyzers);
        self.table_field_analyzers
            .restore(&snapshot.table_field_analyzers);
        self.foreign_wrappers.restore(&snapshot.foreign_wrappers);
        self.foreign_servers.restore(&snapshot.foreign_servers);
        self.user_mappings.restore(&snapshot.user_mappings);
        self.foreign_catalog.restore(&snapshot.foreign_catalog);
        self.builtin_routine_security
            .restore(&snapshot.builtin_routine_security);
        self.system_relation_security
            .restore(&snapshot.system_relation_security);
        self.sql_user_functions
            .restore(&snapshot.sql_user_functions);
        self.enums.restore(&snapshot.enums);
        self.ranges.restore(&snapshot.ranges);
        self.shells.restore(&snapshot.shells);
        self.comments.restore(&snapshot.comments);
        self.composites.restore(&snapshot.composites);
        self.domains.restore(&snapshot.domains);
        self.roles.restore(&snapshot.roles);
        self.role_memberships.restore(&snapshot.role_memberships);
        self.triggers.restore(&snapshot.triggers);
        self.rules.restore(&snapshot.rules);
    }
}

pub(super) struct SessionContext {
    pub(super) extension_script: uqa_execution::catalog::extensions::ScriptState,
    pub(super) backend_started_at_micros: i64,
    pub(super) command_activity: Mutex<uqa_execution::catalog::activity::BackendCommand>,
    pub(super) activity_wait: Mutex<Option<uqa_sql::catalog::wait_events::BackendWait>>,
    /// Private storage snapshots have no SQL backend activity. Client sessions and automatic analysis publish their actual connection kind.
    pub(super) activity_connection:
        RwLock<Option<uqa_execution::catalog::activity::BackendConnection>>,
    /// Start of the outer SQL message, shared with nested execution and portal workers.
    pub(super) statement_started_at_micros: AtomicI64,
    /// Positive process identifier exposed by `pg_backend_pid()` and asynchronous notification responses. Portal workers share the owning session context and therefore retain the same identifier.
    backend_process_id: crate::notifications::BackendProcessID,
    pub(super) security_label_providers:
        RwLock<uqa_execution::catalog::security_labels::SecurityLabelProviders>,
    /// Host transport policy is monotonic and nontransactional; rollback and DISCARD cannot restore SQL listener capability.
    pub(super) notification_subscriptions_required: AtomicBool,
    /// Transactional session values share one lock so snapshots and restores
    /// cannot observe a mixture of old and new search-path, sequence,
    /// or statement-cache state.
    pub(super) state: SessionStateLock,
    /// Configuration state that transactions do not restore: custom parameter placeholders, loaded libraries and the values the client set at startup.
    pub(super) parameters: Mutex<crate::session::SessionParameterRegistry>,
    /// The bytes a query workspace may hold before it spills when the host bounds it below `work_mem`; 0 leaves `work_mem` in effect.
    pub(super) query_memory_limit: std::sync::atomic::AtomicUsize,
    /// Explicit close, owner Drop and automatic termination share one cleanup owner and its retained completion responsibility.
    pub(super) closure: crate::transactions::SessionClosure,
    /// Prepared definitions belong to the connection and survive transaction or
    /// savepoint rollback, including definitions created or removed after a boundary.
    pub(super) prepared: RwLock<
        uqa_core::memory::OwnedMap<
            uqa_core::memory::Produced<String>,
            super::PreparedStatementPlan,
        >,
    >,
    pub(super) next_prepared_handle: std::sync::atomic::AtomicU64,
    /// `PostgreSQL` sequence reservations are session-local and nontransactional. They are intentionally kept outside `SessionStateSnapshot` so rollback never rewinds consumption or restores blocks discarded by `ALTER SEQUENCE`.
    pub(super) sequence_caches:
        Mutex<BTreeMap<super::RelationIdentity, super::SessionSequenceCache>>,
    /// The sequence catalog as this session last read it from the latest commit, kept while nothing it was read from has changed.
    pub(super) sequence_snapshot: Mutex<Option<crate::sequence_snapshot::SequenceSnapshotMemo>>,
    pub(super) enum_type_comparison_states: uqa_sql::expr::enums::EnumTypeComparisonStates,
    pub(super) anonymous_record_types: uqa_sql::expr::composites::AnonymousRecordTypes,
    pub(super) range_comparison_states:
        uqa_execution::catalog::range_type::support::RangeComparisonStates,
    /// How many times this session read the sequence catalog instead of reusing its last read.
    #[cfg(test)]
    pub(super) sequence_snapshot_reads: std::sync::atomic::AtomicU64,
    /// `PostgreSQL`'s session PRNG is not transactional: failed statements and
    /// transaction or savepoint rollback leave every consumed draw in place.
    pub(super) random_state: Mutex<super::SessionRandomState>,
    pub(super) transactions: Mutex<Vec<TransactionFrame>>,
    pub(super) completion_counters: Mutex<crate::transactions::CompletionCounters>,
    /// Memory and serialized providers retain query selections under one session allowance, shared by nested workers and surviving views.
    pub(super) query_retention: uqa_core::memory::MemoryBudget,
    pub(super) regex_cache: Mutex<Option<Arc<uqa_sql::expr::RegexCache>>>,
    pub(super) diskann_temporary: uqa_storage::diskann_index::build::DiskANNTemporaryBudget,
    /// One row-lock recheck context per in-flight SQL statement. Query-bearing commands, prepared execution, and `EXPLAIN ANALYZE` spawn nested plan executors that must share the outermost statement's context, while a host-callback statement nested inside another statement owns its own frame.
    pub(super) row_lock_statements: Mutex<
        Vec<Option<std::sync::Arc<uqa_execution::row_locks::retry_cache::RowLockRetryCache>>>,
    >,
    pub(super) command_mutation_overlays: Mutex<Vec<CommandMutationOverlay>>,
    pub(super) portals: Mutex<uqa_core::memory::OwnedMap<String, super::SessionPortalState>>,
    pub(super) portal_registry: uqa_execution::statement::portal::PortalRegistry,
    pub(super) next_portal_transaction_origin: Mutex<u64>,
    pub(super) large_object_descriptors:
        Mutex<uqa_execution::query::large_objects::LargeObjectDescriptors>,
    pub(crate) statistics_worker: AtomicBool,
    pub(crate) statistics_client: AtomicBool,
    /// Enum labels that the outermost transaction added to types it did not create; they become usable at commit. Label checks run while catalog restoration holds the transaction stack, so this state has its own lock.
    pub(crate) uncommitted_enum_labels: Mutex<uqa_execution::schema::enums::UncommittedEnumLabels>,
    /// Routine source bodies this session compiled, as `PostgreSQL`'s backend-local function cache keeps them. The cache is not transactional, and portal workers share it with their session.
    pub(crate) cumulative: uqa_execution::cumulative::SessionStatistics,
    pub(crate) routine_bodies: uqa_execution::routines::invocation::bodies::SessionRoutineBodies,
    /// Physical blocks reserved by this session for heap generations that a rollback can still restore.
    displaced_tuple_blocks: Mutex<
        uqa_core::memory::OwnedMap<
            uqa_storage::document_store::identifiers::DocumentIdNamespace,
            uqa_storage::document_store::TupleLocationCursor,
        >,
    >,
}

#[derive(Clone)]
pub(super) enum RuntimeParameterValue {
    Setting(Option<String>),
    SearchPath {
        setting: Option<String>,
        path: Arc<Vec<String>>,
    },
    Role(Option<Arc<uqa_sql::catalog::roles::identity::RoleBinding>>),
    SessionAuthorization(Arc<uqa_sql::catalog::roles::identity::RoleBinding>),
}

impl SessionContext {
    pub(super) fn release_transaction_object_state(&self) {
        self.large_object_descriptors.lock().finish_transaction();
        self.uncommitted_enum_labels.lock().clear();
        self.displaced_tuple_blocks.lock().clear();
    }

    pub(super) fn with_retention(
        random_state: super::SessionRandomState,
        query_retention: uqa_core::memory::MemoryBudget,
    ) -> Self {
        let state = super::SessionState {
            values: super::SessionValues {
                search_path: crate::session::default_search_path().into(),
                ..super::SessionValues::default()
            },
            ..super::SessionState::default()
        };
        let backend_started_at_micros = uqa_core::clock_timestamp_micros();
        Self {
            backend_started_at_micros,
            activity_wait: Mutex::new(None),
            activity_connection: RwLock::new(None),
            extension_script: uqa_execution::catalog::extensions::ScriptState::default(),
            command_activity: Mutex::new(
                uqa_execution::catalog::activity::BackendCommand::connected(
                    backend_started_at_micros,
                ),
            ),
            statement_started_at_micros: AtomicI64::new(0),
            backend_process_id: crate::notifications::BackendProcessID::new(),
            security_label_providers: RwLock::default(),
            notification_subscriptions_required: AtomicBool::new(false),
            state: SessionStateLock::new(state),
            parameters: Mutex::new(crate::session::SessionParameterRegistry::default()),
            query_memory_limit: std::sync::atomic::AtomicUsize::new(0),
            closure: crate::transactions::SessionClosure::default(),
            prepared: RwLock::new(uqa_core::memory::OwnedMap::new()),
            next_prepared_handle: std::sync::atomic::AtomicU64::new(0),
            sequence_caches: Mutex::new(BTreeMap::new()),
            sequence_snapshot: Mutex::new(None),
            enum_type_comparison_states: uqa_sql::expr::enums::EnumTypeComparisonStates::default(),
            anonymous_record_types: uqa_sql::expr::composites::AnonymousRecordTypes::new(
                &query_retention,
            ),
            range_comparison_states:
                uqa_execution::catalog::range_type::support::RangeComparisonStates::default(),
            #[cfg(test)]
            sequence_snapshot_reads: std::sync::atomic::AtomicU64::new(0),
            random_state: Mutex::new(random_state),
            transactions: Mutex::new(Vec::new()),
            completion_counters: Mutex::new(crate::transactions::CompletionCounters::default()),
            regex_cache: Mutex::new(None),
            query_retention,
            diskann_temporary: uqa_storage::diskann_index::build::DiskANNTemporaryBudget::new(
                uqa_storage::diskann_index::DiskANNIndexOptions::DEFAULT_TEMPORARY_BYTES,
            ),
            row_lock_statements: Mutex::new(Vec::new()),
            command_mutation_overlays: Mutex::new(Vec::new()),
            portals: Mutex::default(),
            portal_registry: uqa_execution::statement::portal::PortalRegistry::default(),
            next_portal_transaction_origin: Mutex::new(1),
            large_object_descriptors: Mutex::default(),
            statistics_worker: AtomicBool::new(false),
            statistics_client: AtomicBool::new(false),
            uncommitted_enum_labels: Mutex::new(
                uqa_execution::schema::enums::UncommittedEnumLabels::default(),
            ),
            cumulative: uqa_execution::cumulative::SessionStatistics::default(),
            routine_bodies:
                uqa_execution::routines::invocation::bodies::SessionRoutineBodies::default(),
            displaced_tuple_blocks: Mutex::default(),
        }
    }

    pub(super) fn backend_process_id(&self) -> i32 {
        self.backend_process_id.get()
    }

    pub(super) fn install_database_backend_process_id(&self, process_id: i32) {
        self.backend_process_id.install(process_id);
    }
}

pub(super) struct RuntimeExtensions {
    pub(super) packages: crate::extensions::ExtensionRegistry,
    pub(super) subscription_publisher: Arc<RwLock<Option<Arc<dyn crate::SubscriptionPublisher>>>>,
    pub(super) configuration: Arc<RwLock<crate::ServerConfiguration>>,
    pub(super) parallel: uqa_execution::parallel::ParallelExecutor,
    pub(super) foreign_memory_tables:
        Arc<RwLock<BTreeMap<RelationIdentity, Vec<uqa_sql::ResultRow>>>>,
    pub(super) functions: Arc<crate::sql_registry::Registry>,
    pub(super) analyzer_resources: Option<uqa_analysis::AnalyzerResources>,
}

impl RuntimeExtensions {
    pub(super) fn new(session: &Arc<SessionContext>, gate: &Arc<StatementGate>) -> Self {
        Self {
            packages: crate::extensions::ExtensionRegistry::default(),
            configuration: Arc::default(),
            subscription_publisher: Arc::default(),
            parallel: uqa_execution::parallel::ParallelExecutor::default(),
            foreign_memory_tables: Arc::new(RwLock::new(BTreeMap::new())),
            functions: Arc::new(crate::sql_registry::Registry::new(session, gate)),
            analyzer_resources: None,
        }
    }

    pub(super) fn shared_from(source: &Self) -> Self {
        Self {
            packages: source.packages.clone(),
            configuration: Arc::clone(&source.configuration),
            subscription_publisher: Arc::clone(&source.subscription_publisher),
            parallel: source.parallel.clone(),
            foreign_memory_tables: source.foreign_memory_tables.clone(),
            functions: Arc::clone(&source.functions),
            analyzer_resources: source.analyzer_resources.clone(),
        }
    }
}

thread_local! {
    static DELEGATED_STATEMENT_GATES: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

pub(super) struct StatementGate {
    mutex: ReentrantMutex<()>,
}

impl StatementGate {
    fn new() -> Self {
        Self {
            mutex: ReentrantMutex::new(()),
        }
    }

    pub(super) fn lock(&self) -> Option<parking_lot::ReentrantMutexGuard<'_, ()>> {
        let identity = std::ptr::from_ref(self) as usize;
        let delegated =
            DELEGATED_STATEMENT_GATES.with(|delegated| delegated.borrow().contains(&identity));
        (!delegated).then(|| self.mutex.lock())
    }

    /// Hold the gate only if no other thread holds it.
    pub(super) fn try_lock(&self) -> Option<parking_lot::ReentrantMutexGuard<'_, ()>> {
        self.mutex.try_lock()
    }

    /// Registry changes require an idle session, including on the calling thread.
    pub(super) fn try_lock_idle(&self) -> Option<parking_lot::ReentrantMutexGuard<'_, ()>> {
        if self.mutex.is_owned_by_current_thread() {
            None
        } else {
            self.mutex.try_lock()
        }
    }

    pub(super) fn owns_current_operation(&self) -> bool {
        let identity = std::ptr::from_ref(self) as usize;
        self.mutex.is_owned_by_current_thread()
            || DELEGATED_STATEMENT_GATES.with(|gates| gates.borrow().contains(&identity))
    }

    pub(super) fn lock_with_cancellation(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> Result<Option<parking_lot::ReentrantMutexGuard<'_, ()>>, uqa_core::QueryCancelled> {
        cancellation.check()?;
        let identity = std::ptr::from_ref(self) as usize;
        if DELEGATED_STATEMENT_GATES.with(|delegated| delegated.borrow().contains(&identity)) {
            return Ok(None);
        }
        loop {
            cancellation.check()?;
            if let Some(guard) = self
                .mutex
                .try_lock_for(std::time::Duration::from_millis(10))
            {
                cancellation.check()?;
                return Ok(Some(guard));
            }
            #[cfg(test)]
            crate::notifications::gate_waited();
        }
    }

    pub(super) fn delegate_to_current_thread(&self) -> DelegatedStatementGate<'_> {
        let identity = std::ptr::from_ref(self) as usize;
        DELEGATED_STATEMENT_GATES.with(|delegated| delegated.borrow_mut().push(identity));
        DelegatedStatementGate { gate: self }
    }
}

pub(super) struct DelegatedStatementGate<'gate> {
    gate: &'gate StatementGate,
}

impl Drop for DelegatedStatementGate<'_> {
    fn drop(&mut self) {
        let identity = std::ptr::from_ref(self.gate) as usize;
        DELEGATED_STATEMENT_GATES.with(|delegated| {
            let removed = delegated.borrow_mut().pop();
            debug_assert_eq!(
                removed,
                Some(identity),
                "statement-gate delegation stack mismatch"
            );
        });
    }
}

pub(super) struct QueryRuntime {
    /// Installation and reads share one cell with internal readers and portal workers.
    pub(super) function_context: Arc<std::sync::OnceLock<super::SQLFunctionContext>>,
    pub(super) diagnostics: uqa_execution::query::diagnostics::QueryDiagnostics,
    pub(super) statement_gate: Arc<StatementGate>,
    pub(super) sql_execution_depth: AtomicUsize,
    pub(super) cancellation: uqa_core::CancellationToken,
    pub(super) notices: Arc<uqa_execution::query::NoticeQueue>,
    pub(super) notifications: Arc<Mutex<VecDeque<crate::SQLNotification>>>,
    pub(super) bounded_sql_notifications:
        Mutex<Option<Arc<crate::notifications::SQLNotificationInbox>>>,
    /// The terminations the session has scheduled for its idle period and transaction.
    pub(super) terminations: crate::session::SessionTerminations,
    pub(super) notification_wake: Arc<parking_lot::Condvar>,
    pub(super) function_depth_limit: AtomicUsize,
    pub(super) bayesian_params_cache: RwLock<BTreeMap<String, BayesianBM25Params>>,
    pub(super) catalog_views: Mutex<crate::capabilities::CatalogViewCache>,
    pub(super) regtype_output_cache: uqa_execution::catalog::cache::RegtypeOutputCache,
    pub(super) enum_label_cache: uqa_execution::catalog::enum_type::EnumLabelCache,
    pub(super) composite_descriptor_cache:
        uqa_execution::catalog::composite_type::CompositeDescriptorCache,
    pub(super) physical_index_cache: uqa_execution::catalog::index::physical::PhysicalIndexCache,
    pub(super) enforced_key_cache: uqa_execution::catalog::index::EnforcedKeyCache,
}

impl QueryRuntime {
    /// The runtime of a session whose notices reach the client at `client_level` (`client_min_messages`).
    pub(super) fn new(
        function_depth_limit: usize,
        client_level: Arc<std::sync::atomic::AtomicU8>,
        io_timing: Arc<AtomicBool>,
    ) -> Self {
        Self::with_cancellation(
            function_depth_limit,
            uqa_core::CancellationToken::new(),
            client_level,
            io_timing,
        )
    }

    pub(super) fn with_cancellation(
        function_depth_limit: usize,
        cancellation: uqa_core::CancellationToken,
        client_level: Arc<std::sync::atomic::AtomicU8>,
        io_timing: Arc<AtomicBool>,
    ) -> Self {
        Self {
            function_context: Arc::new(std::sync::OnceLock::new()),
            diagnostics: uqa_execution::query::diagnostics::QueryDiagnostics::new(io_timing),
            statement_gate: Arc::new(StatementGate::new()),
            sql_execution_depth: AtomicUsize::new(0),
            cancellation,
            notices: Arc::new(uqa_execution::query::NoticeQueue::new(client_level)),
            notifications: Arc::new(Mutex::new(VecDeque::new())),
            bounded_sql_notifications: Mutex::new(None),
            terminations: crate::session::SessionTerminations::new(true),
            notification_wake: Arc::new(parking_lot::Condvar::new()),
            function_depth_limit: AtomicUsize::new(function_depth_limit),
            bayesian_params_cache: RwLock::new(BTreeMap::new()),
            catalog_views: Mutex::default(),
            regtype_output_cache: uqa_execution::catalog::cache::RegtypeOutputCache::default(),
            enum_label_cache: uqa_execution::catalog::enum_type::EnumLabelCache::default(),
            composite_descriptor_cache:
                uqa_execution::catalog::composite_type::CompositeDescriptorCache::default(),
            physical_index_cache:
                uqa_execution::catalog::index::physical::PhysicalIndexCache::default(),
            enforced_key_cache: uqa_execution::catalog::index::EnforcedKeyCache::default(),
        }
    }
}

pub(super) struct EpochChannel {
    pub(super) published: Arc<AtomicU64>,
    pub(super) seen: AtomicU64,
    pub(super) dirty: AtomicBool,
    pub(super) refresh: Mutex<()>,
}

impl EpochChannel {
    fn new(initial: u64) -> Self {
        Self {
            published: Arc::new(AtomicU64::new(initial)),
            seen: AtomicU64::new(initial),
            dirty: AtomicBool::new(false),
            refresh: Mutex::new(()),
        }
    }
}

pub(super) struct EpochCoordinator {
    pub(super) storage_cache_revisions: Mutex<Option<uqa_storage::CatalogCacheRevisions>>,
    pub(super) seen_storage_read_view: Mutex<Option<uqa_storage::key_value::KeyValueReadRevision>>,
    pub(super) seen_storage_change_version: AtomicU64,
    pub(super) external_commit_refresh: Mutex<()>,
    pub(super) table_catalog: EpochChannel,
    pub(super) table_data: EpochChannel,
    pub(super) catalog_registry: EpochChannel,
}

/// Invalidation counters shared by an engine and its sibling sessions.
/// Compare for equality within that group. The counters are independent
/// and do not identify a durable database version or a transaction snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EpochSnapshot {
    /// Published changes to table definitions.
    pub table_catalog: u64,
    /// Published changes to table contents.
    pub table_data: u64,
    /// Published changes to other catalog objects.
    pub catalog_registry: u64,
}

impl EpochCoordinator {
    pub(super) fn new() -> Self {
        Self {
            storage_cache_revisions: Mutex::new(None),
            seen_storage_read_view: Mutex::new(None),
            seen_storage_change_version: AtomicU64::new(0),
            external_commit_refresh: Mutex::new(()),
            table_catalog: EpochChannel::new(1),
            table_data: EpochChannel::new(1),
            catalog_registry: EpochChannel::new(1),
        }
    }

    pub(super) fn published_epochs(&self) -> EpochSnapshot {
        EpochSnapshot {
            table_catalog: self.table_catalog.published.load(Ordering::Acquire),
            table_data: self.table_data.published.load(Ordering::Acquire),
            catalog_registry: self.catalog_registry.published.load(Ordering::Acquire),
        }
    }

    pub(super) fn share_published_from(&mut self, source: &Self) {
        self.share_published_from_at(
            source,
            EpochSnapshot {
                table_catalog: 0,
                table_data: 0,
                catalog_registry: 0,
            },
        );
    }

    pub(super) fn share_published_from_at(&mut self, source: &Self, observed: EpochSnapshot) {
        self.table_catalog.published = source.table_catalog.published.clone();
        self.table_data.published = source.table_data.published.clone();
        self.catalog_registry.published = source.catalog_registry.published.clone();
        self.table_catalog
            .seen
            .store(observed.table_catalog, Ordering::Release);
        self.table_data
            .seen
            .store(observed.table_data, Ordering::Release);
        self.catalog_registry
            .seen
            .store(observed.catalog_registry, Ordering::Release);
    }
}

#[cfg(test)]
mod memory_capture_tests;
#[cfg(test)]
mod tests;
