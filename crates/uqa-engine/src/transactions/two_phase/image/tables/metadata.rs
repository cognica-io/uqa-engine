//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A metadata change on a surviving table owns no heap rows. Independent
//! prepared writers merge only their changes to the analysis counters.

use super::{inconsistent, Engine, RelationIdentity, StorageBackendResult, TableState};
use crate::{
    state::CatalogGeneration, statistics::MaintenanceState, tables::TableStatistics,
    TableDataSnapshot,
};
use serde::{Deserialize, Serialize};
use uqa_sql::schema::relation_options::TableOptions;
use uqa_storage::StorageBackendError;

#[derive(Serialize, Deserialize)]
pub(super) struct MetadataChange {
    name: RelationIdentity,
    object: [u8; 16],
    options: Option<(TableOptions, TableOptions)>,
    counters: Option<(MaintenanceState, MaintenanceState)>,
    sample: Option<TableSample>,
}

impl MetadataChange {
    pub(super) fn capture(
        engine: &Engine,
        name: &RelationIdentity,
        old: &TableDataSnapshot,
        table: &TableState,
    ) -> StorageBackendResult<Option<Self>> {
        let options =
            (!CatalogGeneration::ptr_eq(&old.storage_options, &table.storage_options.generation()))
                .then(|| {
                    (
                        (***old.storage_options).clone(),
                        table.storage_options.read().clone(),
                    )
                })
                .filter(|(before, after)| before.entries() != after.entries());
        let counters = (!CatalogGeneration::ptr_eq(
            &old.statistics_maintenance,
            &table.statistics_maintenance.snapshot(),
        ))
        .then(|| {
            (
                (**old.statistics_maintenance).clone(),
                table.statistics_maintenance.read().clone(),
            )
        })
        .filter(|(before, after)| before != after);
        let sample =
            (!CatalogGeneration::ptr_eq(&old.column_stats, &table.column_stats.snapshot()))
                .then(|| TableSample::capture(engine, table))
                .transpose()?;
        if options.is_none() && counters.is_none() && sample.is_none() {
            return Ok(None);
        }
        Ok(Some(Self {
            name: name.clone(),
            object: old.object_id,
            options,
            counters,
            sample,
        }))
    }

    pub(super) fn install(self, engine: &Engine) -> StorageBackendResult<()> {
        let tables = engine.storage.tables.read();
        let table = tables
            .get(&self.name)
            .filter(|t| t.object_id() == self.object)
            .ok_or_else(inconsistent)?;
        if let Some((previous, options)) = self.options {
            let mut current = table.storage_options.write();
            if current.entries() != previous.entries() {
                return Err(inconsistent());
            }
            *current = options;
        }
        if let Some((before, after)) = self.counters {
            let mut current = table.statistics_maintenance.write();
            *current = if *current == before {
                after
            } else {
                MaintenanceState::merge(&before, &after, &current)
                    .map_err(uqa_storage::mvcc::VersionError::into_storage_error)?
                    .ok_or_else(inconsistent)?
            };
            if current.dirty() || current.invalidates_existing_statistics() {
                *table.column_stats_dirty.write() = true;
            }
        }
        if let Some(sample) = self.sample {
            let restored = sample.decode(engine, table.statistics_maintenance.read().clone())?;
            *table.column_stats.write() = restored.columns;
            *table.column_stats_loaded.write() = restored.loaded;
            *table.column_stats_dirty.write() = restored.dirty || restored.maintenance.dirty();
        }
        Ok(())
    }
}

/// Column distributions use the same lossless image as a memory backup.
#[derive(Serialize, Deserialize)]
pub(super) struct TableSample {
    columns: Vec<u8>,
    loaded: bool,
    dirty: bool,
}

fn sample_error(error: uqa_sql::SQLError) -> StorageBackendError {
    StorageBackendError::backend("prepared column statistics", error)
}

impl TableSample {
    pub(super) fn capture(engine: &Engine, table: &TableState) -> StorageBackendResult<Self> {
        let control = engine.query_retention_control().map_err(sample_error)?;
        let mut columns = Vec::new();
        table
            .column_stats
            .read()
            .image_reader(control.memory(), control.cancellation())
            .map_err(sample_error)?
            .write_to(&mut columns)
            .map_err(sample_error)?;
        Ok(Self {
            columns,
            loaded: *table.column_stats_loaded.read(),
            dirty: *table.column_stats_dirty.read(),
        })
    }

    pub(super) fn decode(
        self,
        engine: &Engine,
        maintenance: MaintenanceState,
    ) -> StorageBackendResult<TableStatistics> {
        let control = engine.query_retention_control().map_err(sample_error)?;
        let columns = uqa_planner::ColumnStatistics::read_image(
            &mut self.columns.as_slice(),
            control.memory(),
            control.cancellation(),
        )
        .map_err(sample_error)?;
        Ok(TableStatistics {
            columns,
            loaded: self.loaded,
            dirty: self.dirty,
            maintenance,
        })
    }
}
