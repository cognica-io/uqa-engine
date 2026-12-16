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
    casts::{CapturedCasts, Casts},
    collations::registry::{CapturedCollationDefinitions, CollationDefinitions},
    composite_type::StoredComposite,
    domain::StoredDomain,
    enum_type::StoredEnum,
    events::{CapturedEventTriggers, EventTriggers, RuleCatalog, TriggerCatalog},
    extensions::{CapturedExtensions, InstalledExtensions},
    extensions::{CapturedInitialPrivileges, InitialPrivileges},
    extensions::{CapturedModelInstances, ModelInstances},
    extensions::{CapturedModelStatistics, ModelStatistics},
    foreign_server::ForeignServers,
    foreign_user_mapping::{CapturedUserMappings, UserMappings},
    foreign_wrapper::ForeignWrappers,
    graph_oids::{CapturedGraphOidRegistry, GraphOidRegistry},
    index::operator_families::declared::{CapturedIndexSupport, IndexSupport},
    operators::declared::{CapturedOperators, Operators},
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

use crate::state::{CatalogGeneration, DurableCatalogState};
use uqa_sql::{catalog::named_definitions::prepared::CatalogChange, SQLError};
use uqa_storage::read_control::StorageReadControl;

fn read_catalog(
    control: &StorageReadControl,
    mut read: impl FnMut(&mut [u8]) -> Result<usize, SQLError>,
) -> Result<Vec<u8>, SQLError> {
    let mut bytes = Vec::new();
    let mut memory = control.memory().empty_reservation();
    let mut buffer = [0; 4096];
    loop {
        let count = read(&mut buffer)?;
        if count == 0 {
            return Ok(bytes);
        }
        memory.grow(count)?;
        bytes.extend_from_slice(&buffer[..count]);
    }
}

macro_rules! catalog_sources {
    ($($field:ident: $source:ty => $image:ty, $producer:path $(,$resource:ident)?;)+) => {
        /// Every registered SQL definition uses the same capture and decode
        /// contract in the prepared journal and in memory backups.
        #[derive(Default, serde::Serialize, serde::Deserialize)]
        pub(crate) struct PreparedCatalogs {
            sequences: uqa_execution::catalog::sequence::registry::PreparedSequences,
            comments: uqa_execution::catalog::comments::PreparedComments,
            $(#[serde(skip_serializing_if = "Option::is_none")]
              $field: Option<CatalogChange>,)+
        }

        impl PreparedCatalogs {
            $(fn $field(value: &$source, control: &StorageReadControl) -> Result<Vec<u8>, SQLError> {
                let captured = $producer(value, &control.production_control())?;
                let mut reader = captured.image_reader($(control.$resource(),)?control.cancellation())?;
                read_catalog(control, |bytes| reader.read(bytes))
            })+

            pub(crate) fn capture(
                before: &DurableCatalogSnapshot, current: &DurableCatalogState, control: &StorageReadControl,
            ) -> Result<Self, SQLError> {
                let mut changes = Self {
                    sequences: uqa_execution::catalog::sequence::registry::PreparedSequences::capture(&before.sequences, &current.sequences.read())?,
                    ..Self::default()
                };
                let comments = current.comments.snapshot();
                if !CatalogGeneration::ptr_eq(&before.comments, &comments) {
                    changes.comments = uqa_execution::catalog::comments::PreparedComments::capture(&before.comments, &comments);
                }
                $({
                    let value = current.$field.snapshot();
                    if !CatalogGeneration::ptr_eq(&before.$field, &value) {
                        changes.$field = CatalogChange::capture(&*before.$field, &*value, |row| Self::$field(row, control))?;
                    }
                })+
                Ok(changes)
            }

            pub(crate) fn apply(
                self, target: &DurableCatalogState, control: &StorageReadControl,
            ) -> Result<(), SQLError> {
                if !self.sequences.is_empty() {
                    self.sequences.apply(&mut target.sequences.write())?;
                }
                if !self.comments.is_empty() {
                    self.comments.apply(&mut target.comments.write())?;
                }
                $(if let Some(change) = self.$field {
                    change.apply(
                        &mut *target.$field.write(),
                        &control.production_control(),
                        |value| Self::$field(value, control),
                        |mut bytes| {
                            <$source>::image_input(control.memory(), control.memory(), control.cancellation())?.read(&mut bytes)
                        },
                    )?;
                })+
                Ok(())
            }
        }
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
    domains: uqa_sql::catalog::type_definitions::TypeDefinitions<StoredDomain> => uqa_sql::catalog::type_definitions::CapturedTypeDefinitions<StoredDomain>, uqa_sql::catalog::type_definitions::TypeDefinitions::capture, memory;
    enums: uqa_sql::catalog::type_definitions::TypeDefinitions<StoredEnum> => uqa_sql::catalog::type_definitions::CapturedTypeDefinitions<StoredEnum>, uqa_sql::catalog::type_definitions::TypeDefinitions::capture;
    composites: uqa_sql::catalog::type_definitions::TypeDefinitions<StoredComposite> => uqa_sql::catalog::type_definitions::CapturedTypeDefinitions<StoredComposite>, uqa_sql::catalog::type_definitions::TypeDefinitions::capture;
    ranges: uqa_sql::catalog::type_definitions::TypeDefinitions<StoredRange> => uqa_sql::catalog::type_definitions::CapturedTypeDefinitions<StoredRange>, uqa_sql::catalog::type_definitions::TypeDefinitions::capture;
    shells: uqa_sql::catalog::type_definitions::TypeDefinitions<StoredShellType> => uqa_sql::catalog::type_definitions::CapturedTypeDefinitions<StoredShellType>, uqa_sql::catalog::type_definitions::TypeDefinitions::capture;
    schemas: SchemaRegistry => uqa_sql::catalog::security::schema_registry::CapturedSchemaRegistry, SchemaRegistry::capture;
    views: uqa_sql::catalog::stored_view::ViewDefinitions => uqa_sql::catalog::stored_view::CapturedViewDefinitions, uqa_sql::catalog::stored_view::ViewDefinitions::capture, memory;
    sql_user_functions: uqa_sql::routines::registry::RoutineRegistry => uqa_sql::routines::registry::CapturedRoutines, uqa_sql::routines::registry::RoutineRegistry::capture, memory;
    roles: RoleDefinitions => uqa_sql::catalog::roles::CapturedRoleDefinitions, RoleDefinitions::capture;
    role_memberships: RoleMemberships => uqa_sql::catalog::roles::CapturedRoleMemberships, RoleMemberships::capture;
    database_security: DatabaseAuthority => CapturedDatabaseAuthority, DatabaseAuthority::capture;
    role_settings: RoleSettings => CapturedRoleSettings, RoleSettings::capture;
    parameter_grants: ParameterGrants => CapturedParameterGrants, ParameterGrants::capture;
    security_labels: SecurityLabels => CapturedSecurityLabels, SecurityLabels::capture;
    index_support: IndexSupport => CapturedIndexSupport, IndexSupport::capture;
    operators: Operators => CapturedOperators, Operators::capture;
    casts: Casts => CapturedCasts, Casts::capture;
    transforms: Transforms => CapturedTransforms, Transforms::capture;
    event_triggers: EventTriggers => CapturedEventTriggers, EventTriggers::capture;
    statistics_objects: StatisticsObjects => CapturedStatisticsObjects, StatisticsObjects::capture, memory;
    installed_extensions: InstalledExtensions => CapturedExtensions, InstalledExtensions::capture, memory;
    model_instances: ModelInstances => CapturedModelInstances, ModelInstances::capture, memory;
    model_statistics: ModelStatistics => CapturedModelStatistics, ModelStatistics::capture, memory;
    initial_privileges: InitialPrivileges => CapturedInitialPrivileges, InitialPrivileges::capture, memory;
    publications: Publications => CapturedPublications, Publications::capture, memory;
    subscriptions: Subscriptions => CapturedSubscriptions, Subscriptions::capture, memory;
    replication_origins: ReplicationOrigins => CapturedReplicationOrigins, ReplicationOrigins::capture, memory;
    large_objects: LargeObjects => CapturedLargeObjects, LargeObjects::capture;
    text_search_definitions: TextSearchDefinitions => CapturedTextSearchDefinitions, TextSearchDefinitions::capture;
    collation_definitions: CollationDefinitions => CapturedCollationDefinitions, CollationDefinitions::capture;
    default_acls: uqa_sql::catalog::security::default_acl::DefaultACLs => uqa_sql::catalog::security::default_acl::CapturedDefaultACLs, uqa_sql::catalog::security::default_acl::DefaultACLs::capture;
    builtin_routine_security: uqa_sql::catalog::security::builtin_routines::BuiltinRoutineSecurities => uqa_sql::catalog::security::builtin_routines::CapturedBuiltinRoutineSecurities, uqa_sql::catalog::security::builtin_routines::BuiltinRoutineSecurities::capture;
    system_relation_security: uqa_sql::catalog::security::system_relations::SystemRelationSecurities => uqa_sql::catalog::security::system_relations::CapturedSystemRelationSecurities, uqa_sql::catalog::security::system_relations::SystemRelationSecurities::capture;
    foreign_wrappers: ForeignWrappers => uqa_sql::catalog::foreign_wrapper::CapturedForeignWrappers, ForeignWrappers::capture;
    user_mappings: UserMappings => CapturedUserMappings, UserMappings::capture;
    foreign_servers: ForeignServers => uqa_sql::catalog::foreign_server::CapturedForeignServers, ForeignServers::capture;
    triggers: TriggerCatalog => uqa_sql::catalog::events::CapturedEventCatalog<uqa_sql::catalog::events::StoredTrigger>, TriggerCatalog::capture, memory;
    rules: RuleCatalog => uqa_sql::catalog::events::CapturedEventCatalog<uqa_sql::catalog::events::StoredRule>, RuleCatalog::capture, memory;
    graph_catalog_oids: GraphOidRegistry => CapturedGraphOidRegistry, GraphOidRegistry::capture;
}
