//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog slots select the original owner; encoding remains in SQL, Execution or Storage.

use super::readers::{captured, sql_error, ReadFn};
use crate::state::SnapshotCut;
use uqa_storage::{
    backup::MemoryCatalogSlot, image_io::ImageReader, read_control::StorageReadControl,
    StorageBackendResult,
};

pub(super) fn image(
    source: &SnapshotCut,
    slot: MemoryCatalogSlot,
    control: &StorageReadControl,
) -> StorageBackendResult<ImageReader<'static>> {
    macro_rules! sql_image {
        ($key:expr, $read:ident $(,$resource:ident)?) => {
            captured($key, &source.cut, control, |value, control| {
                let mut reader = value
                    .$read($(control.$resource(),)?control.cancellation())
                    .map_err(sql_error)?;
                ImageReader::new(
                    ReadFn(move |bytes: &mut [u8]| reader.read(bytes).map_err(sql_error)),
                    control,
                )
            })?
        };
    }
    macro_rules! sql_catalog {
        ($field:ident $(,$resource:ident)?) => {
            sql_image!(&source.catalogs.$field, image_reader $(,$resource)?)
        };
    }
    macro_rules! native {
        ($key:expr) => {
            captured($key, &source.cut, control, |value, control| {
                value.image_reader(control)
            })?
        };
    }
    source.cut.check()?;
    let reader = match slot {
        MemoryCatalogSlot::Domains => sql_catalog!(domains, memory),
        MemoryCatalogSlot::Enums => sql_catalog!(enums),
        MemoryCatalogSlot::Composites => sql_catalog!(composites),
        MemoryCatalogSlot::Ranges => sql_catalog!(ranges),
        MemoryCatalogSlot::Shells => sql_catalog!(shells),
        MemoryCatalogSlot::Schemas => sql_catalog!(schemas),
        MemoryCatalogSlot::Views => sql_catalog!(views, memory),
        MemoryCatalogSlot::StatisticsObjects => sql_catalog!(statistics_objects, memory),
        MemoryCatalogSlot::Extensions => sql_catalog!(installed_extensions, memory),
        MemoryCatalogSlot::ModelInstances => sql_catalog!(model_instances, memory),
        MemoryCatalogSlot::ModelStatistics => sql_catalog!(model_statistics, memory),
        MemoryCatalogSlot::InitialPrivileges => sql_catalog!(initial_privileges, memory),
        MemoryCatalogSlot::Publications => sql_catalog!(publications, memory),
        MemoryCatalogSlot::PreparedTransactions => source.prepared.reader(control)?,
        MemoryCatalogSlot::ReplicationOriginProgress => {
            uqa_storage::replication_log::ReplicationImage::image_reader(
                source.origin_progress.clone(),
                control,
            )?
        }
        MemoryCatalogSlot::Subscriptions => sql_catalog!(subscriptions, memory),
        MemoryCatalogSlot::ReplicationOrigins => sql_catalog!(replication_origins, memory),
        MemoryCatalogSlot::Routines => sql_catalog!(sql_user_functions, memory),
        MemoryCatalogSlot::Roles => sql_catalog!(roles),
        MemoryCatalogSlot::RoleMemberships => sql_catalog!(role_memberships),
        MemoryCatalogSlot::DatabaseSecurity => sql_catalog!(database_security),
        MemoryCatalogSlot::BuiltinRoutineSecurity => sql_catalog!(builtin_routine_security),
        MemoryCatalogSlot::SystemRelationSecurity => sql_catalog!(system_relation_security),
        MemoryCatalogSlot::ForeignWrappers => sql_catalog!(foreign_wrappers),
        MemoryCatalogSlot::ForeignServers => sql_catalog!(foreign_servers),
        MemoryCatalogSlot::Triggers => sql_catalog!(triggers, memory),
        MemoryCatalogSlot::Rules => sql_catalog!(rules, memory),
        MemoryCatalogSlot::GraphIdentifiers => sql_catalog!(graph_catalog_oids),
        MemoryCatalogSlot::SequenceMetadata => sql_image!(&source.sequences, image_reader),
        MemoryCatalogSlot::SequenceAuthority => {
            sql_image!(&source.sequences, authority_image_reader)
        }
        MemoryCatalogSlot::ForeignTables => native!(&source.foreign),
        MemoryCatalogSlot::Indexes => {
            captured(&source.metadata, &source.cut, control, |value, control| {
                value.indexes.image_reader(control)
            })?
        }
        MemoryCatalogSlot::Comments => native!(&source.comments),
        MemoryCatalogSlot::ModelRecords => native!(&source.resources.model_records),
        MemoryCatalogSlot::ScoringParameters => native!(&source.resources.scoring_params),
        MemoryCatalogSlot::DefaultPrivileges => sql_catalog!(default_acls),
        MemoryCatalogSlot::IndexSupport => sql_catalog!(index_support),
        MemoryCatalogSlot::Operators => sql_catalog!(operators),
        MemoryCatalogSlot::Casts => sql_catalog!(casts),
        MemoryCatalogSlot::Transforms => sql_catalog!(transforms),
        MemoryCatalogSlot::EventTriggers => sql_catalog!(event_triggers),
        MemoryCatalogSlot::RoleSettings => sql_catalog!(role_settings),
        MemoryCatalogSlot::UserMappings => sql_catalog!(user_mappings),
        MemoryCatalogSlot::SecurityLabels => sql_catalog!(security_labels),
        MemoryCatalogSlot::TextSearchDefinitions => sql_catalog!(text_search_definitions),
        MemoryCatalogSlot::LargeObjects => sql_catalog!(large_objects),
        MemoryCatalogSlot::CollationDefinitions => sql_catalog!(collation_definitions),
        MemoryCatalogSlot::ParameterGrants => sql_catalog!(parameter_grants),
    };
    source.cut.check()?;
    Ok(reader)
}
