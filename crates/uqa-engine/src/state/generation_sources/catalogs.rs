//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Register the original immutable definitions with their owning durable producers.

use crate::state::{
    CapturedDatabaseAuthority, CatalogCell, DatabaseAuthority, DurableCatalogSnapshot,
    SnapshotTableSources,
};
use uqa_sql::catalog::roles::{
    settings::{CapturedRoleSettings, RoleSettings},
    RoleDefinitions, RoleMemberships,
};
use uqa_sql::catalog::security::large_objects::{CapturedLargeObjects, LargeObjects};
use uqa_sql::catalog::security::parameters::{CapturedParameterGrants, ParameterGrants};
use uqa_sql::catalog::security::schema_registry::SchemaRegistry;
use uqa_sql::catalog::security_labels::{CapturedSecurityLabels, SecurityLabels};
use uqa_sql::catalog::{
    collations::registry::{CapturedCollationDefinitions, CollationDefinitions},
    composite_type::StoredComposite,
    domain::StoredDomain,
    enum_type::StoredEnum,
    events::{CapturedEventTriggers, EventTriggers, RuleCatalog, TriggerCatalog},
    foreign_server::ForeignServers,
    foreign_user_mapping::{CapturedUserMappings, UserMappings},
    foreign_wrapper::ForeignWrappers,
    graph_oids::{CapturedGraphOidRegistry, GraphOidRegistry},
    publications::{CapturedPublications, Publications},
    range_type::StoredRange,
    replication_origins::{CapturedReplicationOrigins, ReplicationOrigins},
    shell_type::StoredShellType,
    statistics::{CapturedStatisticsObjects, StatisticsObjects},
    subscriptions::{CapturedSubscriptions, Subscriptions},
    text_search::definitions::{CapturedTextSearchDefinitions, TextSearchDefinitions},
    transforms::{CapturedTransforms, Transforms},
};
use uqa_storage::{memory_capture::MemoryCaptureRegistry, StorageBackendResult};

macro_rules! catalog_sources {
    ($($field:ident: $source:ty => $image:ty, $producer:path;)+) => {
        pub(super) struct CatalogSources {
            $($field: CatalogCell<$source, $image>,)+
        }

        impl CatalogSources {
            pub(super) fn new(registry: &MemoryCaptureRegistry, durable: &DurableCatalogSnapshot) -> StorageBackendResult<Self> {
                Ok(Self {
                    $($field: CatalogCell::capture_source(durable.$field.clone(), Some(registry), $producer)?,)+
                })
            }

            pub(super) fn select(&self, tables: &mut SnapshotTableSources) -> StorageBackendResult<()> {
                $(tables.select(&self.$field.key()?)?;)+
                Ok(())
            }

            #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
            pub(super) fn keys(&self, control: &uqa_storage::read_control::StorageReadControl) -> StorageBackendResult<uqa_core::memory::Budgeted<CatalogKeys>> {
                let keys = CatalogKeys { $($field: self.$field.key()?,)+ };
                let mut bytes = size_of::<CatalogKeys>();
                $(bytes = bytes.checked_add(keys.$field.retained_source_bytes()).ok_or(uqa_core::memory::MemoryError::SizeOverflow)?;)+
                Ok(uqa_core::memory::Budgeted::new(keys, control.memory().reserve(bytes)?))
            }
        }

        #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
        pub(crate) struct CatalogKeys {
            $(pub(crate) $field: uqa_storage::memory_capture::MemoryCaptureKey<uqa_storage::memory_capture::CapturedMemoryValue<$image>>,)+
        }
    }
}

catalog_sources! {
    domains: uqa_sql::catalog::type_definitions::TypeDefinitions<StoredDomain> => uqa_sql::catalog::type_definitions::CapturedTypeDefinitions<StoredDomain>, uqa_sql::catalog::type_definitions::TypeDefinitions::capture;
    enums: uqa_sql::catalog::type_definitions::TypeDefinitions<StoredEnum> => uqa_sql::catalog::type_definitions::CapturedTypeDefinitions<StoredEnum>, uqa_sql::catalog::type_definitions::TypeDefinitions::capture;
    composites: uqa_sql::catalog::type_definitions::TypeDefinitions<StoredComposite> => uqa_sql::catalog::type_definitions::CapturedTypeDefinitions<StoredComposite>, uqa_sql::catalog::type_definitions::TypeDefinitions::capture;
    ranges: uqa_sql::catalog::type_definitions::TypeDefinitions<StoredRange> => uqa_sql::catalog::type_definitions::CapturedTypeDefinitions<StoredRange>, uqa_sql::catalog::type_definitions::TypeDefinitions::capture;
    shells: uqa_sql::catalog::type_definitions::TypeDefinitions<StoredShellType> => uqa_sql::catalog::type_definitions::CapturedTypeDefinitions<StoredShellType>, uqa_sql::catalog::type_definitions::TypeDefinitions::capture;
    schemas: SchemaRegistry => uqa_sql::catalog::security::schema_registry::CapturedSchemaRegistry, SchemaRegistry::capture;
    views: uqa_sql::catalog::stored_view::ViewDefinitions => uqa_sql::catalog::stored_view::CapturedViewDefinitions, uqa_sql::catalog::stored_view::ViewDefinitions::capture;
    sql_user_functions: uqa_sql::routines::registry::RoutineRegistry => uqa_sql::routines::registry::CapturedRoutines, uqa_sql::routines::registry::RoutineRegistry::capture;
    roles: RoleDefinitions => uqa_sql::catalog::roles::CapturedRoleDefinitions, RoleDefinitions::capture;
    role_memberships: RoleMemberships => uqa_sql::catalog::roles::CapturedRoleMemberships, RoleMemberships::capture;
    database_security: DatabaseAuthority => CapturedDatabaseAuthority, DatabaseAuthority::capture;
    role_settings: RoleSettings => CapturedRoleSettings, RoleSettings::capture;
    parameter_grants: ParameterGrants => CapturedParameterGrants, ParameterGrants::capture;
    security_labels: SecurityLabels => CapturedSecurityLabels, SecurityLabels::capture;
    transforms: Transforms => CapturedTransforms, Transforms::capture;
    event_triggers: EventTriggers => CapturedEventTriggers, EventTriggers::capture;
    statistics_objects: StatisticsObjects => CapturedStatisticsObjects, StatisticsObjects::capture;
    publications: Publications => CapturedPublications, Publications::capture;
    subscriptions: Subscriptions => CapturedSubscriptions, Subscriptions::capture;
    replication_origins: ReplicationOrigins => CapturedReplicationOrigins, ReplicationOrigins::capture;
    large_objects: LargeObjects => CapturedLargeObjects, LargeObjects::capture;
    text_search_definitions: TextSearchDefinitions => CapturedTextSearchDefinitions, TextSearchDefinitions::capture;
    collation_definitions: CollationDefinitions => CapturedCollationDefinitions, CollationDefinitions::capture;
    default_acls: uqa_sql::catalog::security::default_acl::DefaultACLs => uqa_sql::catalog::security::default_acl::CapturedDefaultACLs, uqa_sql::catalog::security::default_acl::DefaultACLs::capture;
    builtin_routine_security: uqa_sql::catalog::security::builtin_routines::BuiltinRoutineSecurities => uqa_sql::catalog::security::builtin_routines::CapturedBuiltinRoutineSecurities, uqa_sql::catalog::security::builtin_routines::BuiltinRoutineSecurities::capture;
    system_relation_security: uqa_sql::catalog::security::system_relations::SystemRelationSecurities => uqa_sql::catalog::security::system_relations::CapturedSystemRelationSecurities, uqa_sql::catalog::security::system_relations::SystemRelationSecurities::capture;
    foreign_wrappers: ForeignWrappers => uqa_sql::catalog::foreign_wrapper::CapturedForeignWrappers, ForeignWrappers::capture;
    user_mappings: UserMappings => CapturedUserMappings, UserMappings::capture;
    foreign_servers: ForeignServers => uqa_sql::catalog::foreign_server::CapturedForeignServers, ForeignServers::capture;
    triggers: TriggerCatalog => uqa_sql::catalog::events::CapturedEventCatalog<uqa_sql::catalog::events::StoredTrigger>, TriggerCatalog::capture;
    rules: RuleCatalog => uqa_sql::catalog::events::CapturedEventCatalog<uqa_sql::catalog::events::StoredRule>, RuleCatalog::capture;
    graph_catalog_oids: GraphOidRegistry => CapturedGraphOidRegistry, GraphOidRegistry::capture;
}
