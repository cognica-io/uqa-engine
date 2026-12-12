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
    macro_rules! sql_catalog {
        ($key:expr) => {
            captured($key, &source.cut, control, |value, control| {
                let mut reader = value
                    .image_reader(control.cancellation())
                    .map_err(sql_error)?;
                ImageReader::new(
                    ReadFn(move |bytes: &mut [u8]| reader.read(bytes).map_err(sql_error)),
                    control,
                )
            })?
        };
    }
    macro_rules! sql_definition {
        ($key:expr) => {
            captured($key, &source.cut, control, |value, control| {
                let mut reader = value
                    .image_reader(control.memory(), control.cancellation())
                    .map_err(sql_error)?;
                ImageReader::new(
                    ReadFn(move |bytes: &mut [u8]| reader.read(bytes).map_err(sql_error)),
                    control,
                )
            })?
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
        MemoryCatalogSlot::Domains => sql_definition!(&source.catalogs.domains),
        MemoryCatalogSlot::Enums => sql_catalog!(&source.catalogs.enums),
        MemoryCatalogSlot::Composites => sql_catalog!(&source.catalogs.composites),
        MemoryCatalogSlot::Ranges => sql_catalog!(&source.catalogs.ranges),
        MemoryCatalogSlot::Shells => sql_catalog!(&source.catalogs.shells),
        MemoryCatalogSlot::Schemas => sql_catalog!(&source.catalogs.schemas),
        MemoryCatalogSlot::Views => sql_definition!(&source.catalogs.views),
        MemoryCatalogSlot::StatisticsObjects => {
            sql_definition!(&source.catalogs.statistics_objects)
        }
        MemoryCatalogSlot::Publications => {
            sql_definition!(&source.catalogs.publications)
        }
        MemoryCatalogSlot::ReplicationOrigins => {
            sql_definition!(&source.catalogs.replication_origins)
        }
        MemoryCatalogSlot::Routines => sql_definition!(&source.catalogs.sql_user_functions),
        MemoryCatalogSlot::Roles => sql_catalog!(&source.catalogs.roles),
        MemoryCatalogSlot::RoleMemberships => sql_catalog!(&source.catalogs.role_memberships),
        MemoryCatalogSlot::DatabaseSecurity => sql_catalog!(&source.catalogs.database_security),
        MemoryCatalogSlot::BuiltinRoutineSecurity => {
            sql_catalog!(&source.catalogs.builtin_routine_security)
        }
        MemoryCatalogSlot::SystemRelationSecurity => {
            sql_catalog!(&source.catalogs.system_relation_security)
        }
        MemoryCatalogSlot::ForeignWrappers => sql_catalog!(&source.catalogs.foreign_wrappers),
        MemoryCatalogSlot::ForeignServers => sql_catalog!(&source.catalogs.foreign_servers),
        MemoryCatalogSlot::Triggers => sql_definition!(&source.catalogs.triggers),
        MemoryCatalogSlot::Rules => sql_definition!(&source.catalogs.rules),
        MemoryCatalogSlot::GraphIdentifiers => sql_catalog!(&source.catalogs.graph_catalog_oids),
        MemoryCatalogSlot::SequenceMetadata => sql_catalog!(&source.sequences),
        MemoryCatalogSlot::SequenceAuthority => {
            captured(&source.sequences, &source.cut, control, |value, control| {
                let mut reader = value
                    .authority_image_reader(control.cancellation())
                    .map_err(sql_error)?;
                ImageReader::new(
                    ReadFn(move |bytes: &mut [u8]| reader.read(bytes).map_err(sql_error)),
                    control,
                )
            })?
        }
        MemoryCatalogSlot::ForeignTables => native!(&source.foreign),
        MemoryCatalogSlot::Indexes => {
            captured(&source.metadata, &source.cut, control, |value, control| {
                value.indexes.image_reader(control)
            })?
        }
        MemoryCatalogSlot::Comments => native!(&source.comments),
        MemoryCatalogSlot::ScoringParameters => native!(&source.resources.scoring_params),
        MemoryCatalogSlot::DefaultPrivileges => sql_catalog!(&source.catalogs.default_acls),
        MemoryCatalogSlot::Transforms => sql_catalog!(&source.catalogs.transforms),
        MemoryCatalogSlot::EventTriggers => sql_catalog!(&source.catalogs.event_triggers),
        MemoryCatalogSlot::RoleSettings => sql_catalog!(&source.catalogs.role_settings),
        MemoryCatalogSlot::UserMappings => sql_catalog!(&source.catalogs.user_mappings),
        MemoryCatalogSlot::SecurityLabels => sql_catalog!(&source.catalogs.security_labels),
        MemoryCatalogSlot::TextSearchDefinitions => {
            sql_catalog!(&source.catalogs.text_search_definitions)
        }
        MemoryCatalogSlot::LargeObjects => sql_catalog!(&source.catalogs.large_objects),
        MemoryCatalogSlot::CollationDefinitions => {
            sql_catalog!(&source.catalogs.collation_definitions)
        }
        MemoryCatalogSlot::ParameterGrants => sql_catalog!(&source.catalogs.parameter_grants),
    };
    source.cut.check()?;
    Ok(reader)
}
