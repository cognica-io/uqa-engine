//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retained owning-crate decoders publish only complete native catalog generations.

use super::{
    invalid, CatalogCell, CatalogGeneration, Destination, DurableCatalogState, Read,
    StorageBackendResult,
};
use uqa_core::image_io::ImageDecoder;
use uqa_execution::catalog::{
    comments::CommentRegistry, composite_type::CompositeRegistry, domain::DomainRegistry,
    enum_type::EnumRegistry, foreign::ForeignCatalog, index::registry::CatalogIndexes,
    range_type::RangeRegistry, shell_type::ShellRegistry,
};
use uqa_sql::catalog::{
    casts::Casts,
    collations::registry::CollationDefinitions,
    events::EventTriggers,
    events::{RuleCatalog, TriggerCatalog},
    extensions::InitialPrivileges,
    extensions::InstalledExtensions,
    extensions::ModelInstances,
    extensions::ModelStatistics,
    foreign_server::ForeignServers,
    foreign_user_mapping::UserMappings,
    foreign_wrapper::ForeignWrappers,
    graph_oids::GraphOidRegistry,
    image::CatalogImageInput,
    index::operator_families::declared::IndexSupport,
    operators::declared::Operators,
    publications::Publications,
    replication_origins::ReplicationOrigins,
    roles::settings::RoleSettings,
    roles::{RoleDefinitions, RoleMemberships},
    security::large_objects::LargeObjects,
    security::parameters::ParameterGrants,
    security::{
        builtin_routines::BuiltinRoutineSecurities, database::DatabaseAuthority,
        default_acl::DefaultACLs, schema_registry::SchemaRegistry,
        system_relations::SystemRelationSecurities,
    },
    security_labels::SecurityLabels,
    statistics::StatisticsObjects,
    stored_view::ViewDefinitions,
    subscriptions::Subscriptions,
    text_search::definitions::TextSearchDefinitions,
    transforms::Transforms,
};
use uqa_sql::{routines::registry::RoutineRegistry, SQLError};
use uqa_storage::{
    backup::MemoryCatalogSlot, catalog::scoring_params::ScoringParameters,
    model_records::MemoryModelRecords, StorageBackendError,
};

pub(super) enum DefinitionInput {
    Domains(CatalogImageInput<DomainRegistry>),
    Views(CatalogImageInput<ViewDefinitions>),
    Routines(CatalogImageInput<RoutineRegistry>),
    Enums(CatalogImageInput<EnumRegistry>),
    Composites(CatalogImageInput<CompositeRegistry>),
    Ranges(CatalogImageInput<RangeRegistry>),
    Shells(CatalogImageInput<ShellRegistry>),
    Schemas(CatalogImageInput<SchemaRegistry>),
    Roles(CatalogImageInput<RoleDefinitions>),
    Memberships(CatalogImageInput<RoleMemberships>),
    Database(CatalogImageInput<DatabaseAuthority>),
    DefaultACLs(CatalogImageInput<DefaultACLs>),
    RoleSettings(CatalogImageInput<RoleSettings>),
    ParameterGrants(CatalogImageInput<ParameterGrants>),
    SecurityLabels(CatalogImageInput<SecurityLabels>),
    IndexSupport(CatalogImageInput<IndexSupport>),
    Operators(CatalogImageInput<Operators>),
    Casts(CatalogImageInput<Casts>),
    Transforms(CatalogImageInput<Transforms>),
    EventTriggers(CatalogImageInput<EventTriggers>),
    StatisticsObjects(CatalogImageInput<StatisticsObjects>),
    Extensions(CatalogImageInput<InstalledExtensions>),
    ModelInstances(CatalogImageInput<ModelInstances>),
    ModelStatistics(CatalogImageInput<ModelStatistics>),
    InitialPrivileges(CatalogImageInput<InitialPrivileges>),
    Publications(CatalogImageInput<Publications>),
    Subscriptions(CatalogImageInput<Subscriptions>),
    ReplicationOrigins(CatalogImageInput<ReplicationOrigins>),
    TextSearchDefinitions(CatalogImageInput<TextSearchDefinitions>),
    CollationDefinitions(CatalogImageInput<CollationDefinitions>),
    LargeObjects(CatalogImageInput<LargeObjects>),
    BuiltinRoutines(CatalogImageInput<BuiltinRoutineSecurities>),
    SystemRelations(CatalogImageInput<SystemRelationSecurities>),
    ForeignWrappers(CatalogImageInput<ForeignWrappers>),
    ForeignServers(CatalogImageInput<ForeignServers>),
    UserMappings(CatalogImageInput<UserMappings>),
    GraphOids(CatalogImageInput<GraphOidRegistry>),
    Indexes(ImageDecoder<CatalogIndexes, SQLError>),
    Comments(ImageDecoder<CommentRegistry, SQLError>),
    ModelRecords(ImageDecoder<MemoryModelRecords, StorageBackendError>),
    Scoring(ImageDecoder<ScoringParameters, StorageBackendError>),
    Triggers(ImageDecoder<TriggerCatalog, SQLError>),
    Rules(ImageDecoder<RuleCatalog, SQLError>),
    ForeignTables(ImageDecoder<ForeignCatalog, SQLError>),
}

impl DefinitionInput {
    pub(super) fn new(
        slot: MemoryCatalogSlot,
        destination: &Destination<'_>,
    ) -> StorageBackendResult<Self> {
        let Destination {
            mutations, control, ..
        } = *destination;
        macro_rules! input {
            ($variant:ident, $ty:ty) => {
                Self::$variant(
                    <$ty>::image_input(control.memory(), mutations, control.cancellation())
                        .map_err(super::super::metadata::sql_error)?,
                )
            };
        }
        Ok(match slot {
            MemoryCatalogSlot::Domains => input!(Domains, DomainRegistry),
            MemoryCatalogSlot::Enums => input!(Enums, EnumRegistry),
            MemoryCatalogSlot::Composites => input!(Composites, CompositeRegistry),
            MemoryCatalogSlot::Ranges => input!(Ranges, RangeRegistry),
            MemoryCatalogSlot::Shells => input!(Shells, ShellRegistry),
            MemoryCatalogSlot::Schemas => match destination.namespace_heap {
                Some(heap) => {
                    use uqa_execution::schema::namespaces::restoration::restore_image_tuple;
                    let heap = heap.clone();
                    let end = destination.namespace_end;
                    let input = SchemaRegistry::image_input_with_tuple_locations(
                        control.memory(),
                        mutations,
                        control.cancellation(),
                        move |name, tuple| restore_image_tuple(name, tuple, end, &heap),
                    )
                    .map_err(super::super::metadata::sql_error)?;
                    Self::Schemas(input)
                }
                None => input!(Schemas, SchemaRegistry),
            },
            MemoryCatalogSlot::Views => input!(Views, ViewDefinitions),
            MemoryCatalogSlot::Routines => input!(Routines, RoutineRegistry),
            MemoryCatalogSlot::Roles => input!(Roles, RoleDefinitions),
            MemoryCatalogSlot::RoleMemberships => input!(Memberships, RoleMemberships),
            MemoryCatalogSlot::DatabaseSecurity => input!(Database, DatabaseAuthority),
            MemoryCatalogSlot::BuiltinRoutineSecurity => {
                input!(BuiltinRoutines, BuiltinRoutineSecurities)
            }
            MemoryCatalogSlot::SystemRelationSecurity => {
                input!(SystemRelations, SystemRelationSecurities)
            }
            MemoryCatalogSlot::ForeignWrappers => input!(ForeignWrappers, ForeignWrappers),
            MemoryCatalogSlot::ForeignServers => input!(ForeignServers, ForeignServers),
            MemoryCatalogSlot::Triggers => input!(Triggers, TriggerCatalog),
            MemoryCatalogSlot::Rules => input!(Rules, RuleCatalog),
            MemoryCatalogSlot::GraphIdentifiers => input!(GraphOids, GraphOidRegistry),
            MemoryCatalogSlot::ForeignTables => input!(ForeignTables, ForeignCatalog),
            MemoryCatalogSlot::Indexes => input!(Indexes, CatalogIndexes),
            MemoryCatalogSlot::Comments => input!(Comments, CommentRegistry),
            MemoryCatalogSlot::ModelRecords => {
                Self::ModelRecords(MemoryModelRecords::image_input(control, mutations)?)
            }
            MemoryCatalogSlot::ScoringParameters => {
                Self::Scoring(ScoringParameters::image_input(control, mutations)?)
            }
            MemoryCatalogSlot::DefaultPrivileges => input!(DefaultACLs, DefaultACLs),
            MemoryCatalogSlot::IndexSupport => input!(IndexSupport, IndexSupport),
            MemoryCatalogSlot::Operators => input!(Operators, Operators),
            MemoryCatalogSlot::Casts => input!(Casts, Casts),
            MemoryCatalogSlot::Transforms => input!(Transforms, Transforms),
            MemoryCatalogSlot::EventTriggers => input!(EventTriggers, EventTriggers),
            MemoryCatalogSlot::StatisticsObjects => input!(StatisticsObjects, StatisticsObjects),
            MemoryCatalogSlot::Extensions => input!(Extensions, InstalledExtensions),
            MemoryCatalogSlot::ModelInstances => input!(ModelInstances, ModelInstances),
            MemoryCatalogSlot::ModelStatistics => input!(ModelStatistics, ModelStatistics),
            MemoryCatalogSlot::InitialPrivileges => input!(InitialPrivileges, InitialPrivileges),
            MemoryCatalogSlot::Publications => input!(Publications, Publications),
            MemoryCatalogSlot::Subscriptions => input!(Subscriptions, Subscriptions),
            MemoryCatalogSlot::ReplicationOrigins => input!(ReplicationOrigins, ReplicationOrigins),
            MemoryCatalogSlot::TextSearchDefinitions => {
                input!(TextSearchDefinitions, TextSearchDefinitions)
            }
            MemoryCatalogSlot::LargeObjects => input!(LargeObjects, LargeObjects),
            MemoryCatalogSlot::CollationDefinitions => {
                input!(CollationDefinitions, CollationDefinitions)
            }
            MemoryCatalogSlot::RoleSettings => input!(RoleSettings, RoleSettings),
            MemoryCatalogSlot::ParameterGrants => input!(ParameterGrants, ParameterGrants),
            MemoryCatalogSlot::UserMappings => input!(UserMappings, UserMappings),
            MemoryCatalogSlot::SecurityLabels => input!(SecurityLabels, SecurityLabels),
            MemoryCatalogSlot::PreparedTransactions
            | MemoryCatalogSlot::ReplicationOriginProgress
            | MemoryCatalogSlot::SequenceMetadata
            | MemoryCatalogSlot::SequenceAuthority => return Err(invalid()),
        })
    }

    pub(super) fn advance(
        &mut self,
        state: &mut DurableCatalogState,
        reader: &mut dyn Read,
        destination: &Destination<'_>,
    ) -> StorageBackendResult<bool> {
        use super::super::metadata::sql_error;
        let window = destination.window;
        macro_rules! publish {
            (resource $input:ident, $field:ident, $ty:ty) => {{
                let step = $input.advance(reader, window);
                publish!(step, $field, $ty, capture_resource_with_control)
            }};
            ($input:ident, $field:ident, $ty:ty) => {{
                let step = $input.advance_with_window(reader, 1, window).map_err(sql_error);
                publish!(step, $field, $ty, capture_source_with_control)
            }};
            (native $input:ident, $field:ident, $ty:ty) => {
                publish!(native $input, $field, $ty, capture_source_with_control)
            };
            (native $input:ident, $field:ident, $ty:ty, $capture:ident) => {{
                let step = $input.advance(reader, window).map_err(sql_error);
                publish!(step, $field, $ty, $capture)
            }};
            ($decoded:expr, $field:ident, $ty:ty, $capture:ident) => {{
                let Some(value) = $decoded? else {
                    return Ok(false);
                };
                state.$field = CatalogCell::$capture(
                    CatalogGeneration::with_budget(value, destination.control.memory())?,
                    destination.registry,
                    <$ty>::capture,
                    Some(destination.control),
                )?;
            }};
        }
        match self {
            Self::Domains(input) => publish!(input, domains, DomainRegistry),
            Self::Enums(input) => publish!(input, enums, EnumRegistry),
            Self::Composites(input) => publish!(input, composites, CompositeRegistry),
            Self::Ranges(input) => publish!(input, ranges, RangeRegistry),
            Self::Shells(input) => publish!(input, shells, ShellRegistry),
            Self::Schemas(input) => publish!(input, schemas, SchemaRegistry),
            Self::Views(input) => publish!(input, views, ViewDefinitions),
            Self::Routines(input) => publish!(input, sql_user_functions, RoutineRegistry),
            Self::Roles(input) => publish!(input, roles, RoleDefinitions),
            Self::Memberships(input) => publish!(input, role_memberships, RoleMemberships),
            Self::Database(input) => publish!(input, database_security, DatabaseAuthority),
            Self::DefaultACLs(input) => publish!(input, default_acls, DefaultACLs),
            Self::RoleSettings(input) => publish!(input, role_settings, RoleSettings),
            Self::ParameterGrants(input) => publish!(input, parameter_grants, ParameterGrants),
            Self::SecurityLabels(input) => publish!(input, security_labels, SecurityLabels),
            Self::IndexSupport(input) => publish!(input, index_support, IndexSupport),
            Self::Operators(input) => publish!(input, operators, Operators),
            Self::Casts(input) => publish!(input, casts, Casts),
            Self::Transforms(input) => publish!(input, transforms, Transforms),
            Self::EventTriggers(input) => publish!(input, event_triggers, EventTriggers),
            Self::StatisticsObjects(input) => {
                publish!(input, statistics_objects, StatisticsObjects);
            }
            Self::Extensions(input) => publish!(input, installed_extensions, InstalledExtensions),
            Self::ModelInstances(input) => publish!(input, model_instances, ModelInstances),
            Self::ModelStatistics(input) => publish!(input, model_statistics, ModelStatistics),
            Self::InitialPrivileges(input) => {
                publish!(input, initial_privileges, InitialPrivileges);
            }
            Self::Publications(input) => publish!(input, publications, Publications),
            Self::Subscriptions(input) => publish!(input, subscriptions, Subscriptions),
            Self::LargeObjects(input) => publish!(input, large_objects, LargeObjects),
            Self::CollationDefinitions(input) => {
                publish!(input, collation_definitions, CollationDefinitions);
            }
            Self::ReplicationOrigins(input) => {
                publish!(input, replication_origins, ReplicationOrigins);
            }
            Self::TextSearchDefinitions(input) => {
                publish!(input, text_search_definitions, TextSearchDefinitions);
            }
            Self::BuiltinRoutines(input) => {
                publish!(input, builtin_routine_security, BuiltinRoutineSecurities);
            }
            Self::SystemRelations(input) => {
                publish!(input, system_relation_security, SystemRelationSecurities);
            }
            Self::ForeignWrappers(input) => publish!(input, foreign_wrappers, ForeignWrappers),
            Self::ForeignServers(input) => publish!(input, foreign_servers, ForeignServers),
            Self::UserMappings(input) => publish!(input, user_mappings, UserMappings),
            Self::GraphOids(input) => publish!(input, graph_catalog_oids, GraphOidRegistry),
            Self::Indexes(input) => publish!(
                native input,
                catalog_indexes,
                CatalogIndexes,
                capture_resource_with_control
            ),
            Self::Triggers(input) => publish!(native input, triggers, TriggerCatalog),
            Self::ForeignTables(input) => publish!(native input, foreign_catalog, ForeignCatalog),
            Self::Rules(input) => publish!(native input, rules, RuleCatalog),
            Self::Comments(input) => publish!(native input, comments, CommentRegistry),
            Self::ModelRecords(input) => {
                publish!(resource input, model_records, MemoryModelRecords);
            }
            Self::Scoring(input) => publish!(resource input, scoring_params, ScoringParameters),
        }
        Ok(true)
    }
}
