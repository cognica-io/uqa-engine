//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Table input transfers each decoded definition into its native immutable owner.

use std::io::Read;
use uqa_core::{image_io::ImageDecodeWindow, memory::Budgeted};
use uqa_sql::{
    ast::{ColumnDef, ForeignKey, TableCheck, TableHierarchy, TableKeyConstraint},
    catalog::{
        relation_attributes::DroppedAttribute, row_security::TableRowSecurity,
        security::BoundTableSecurity, table_definition::TableDefinition,
        table_metadata::TableMetadata,
    },
};
use uqa_storage::{
    backup::OPTIONAL_TABLE_METADATA_SLOT_BIT, read_control::StorageReadControl,
    statistics_maintenance::StatisticsMaintenance, StorageBackendError, StorageBackendResult,
};

mod definitions;
use definitions::DefinitionInput;
pub(super) mod header;
use header::Header;

const REQUIRED_CORE_TABLE_METADATA_SLOTS: u8 = 7;

/// An incomplete candidate is never exposed as a live table. Each transition consumes its previous owner, so failed decoding retires every earlier component.
pub(super) struct MetadataInput {
    properties: Budgeted<Header>,
    last_completed: u8,
    active_slot: Option<u8>,
    input: Option<DefinitionInput>,
    security: Option<TableMetadata<BoundTableSecurity>>,
    columns: Option<TableDefinition<Vec<ColumnDef>>>,
    checks: Option<TableDefinition<Vec<TableCheck>>>,
    row_security: Option<TableDefinition<TableRowSecurity>>,
    foreign_keys: Option<TableMetadata<Vec<ForeignKey>>>,
    keys: Option<TableMetadata<Vec<TableKeyConstraint>>>,
    hierarchy: Option<TableDefinition<TableHierarchy>>,
    dropped: Option<TableMetadata<Vec<DroppedAttribute>>>,
    statistics: Option<uqa_planner::ColumnStatistics>,
    maintenance: Option<StatisticsMaintenance>,
}

pub(super) struct Metadata {
    pub properties: uqa_storage::backup::MemoryTableProperties,
    pub fts_fields: TableMetadata<Vec<String>>,
    pub storage_options: TableMetadata<uqa_sql::schema::relation_options::TableOptions>,
    pub analyzer: uqa_analysis::AnalyzerDefinition,
    pub array_name: TableMetadata<Option<String>>,
    pub security: TableMetadata<BoundTableSecurity>,
    pub columns: TableDefinition<Vec<ColumnDef>>,
    pub checks: TableDefinition<Vec<TableCheck>>,
    pub row_security: TableDefinition<TableRowSecurity>,
    pub foreign_keys: TableMetadata<Vec<ForeignKey>>,
    pub keys: TableMetadata<Vec<TableKeyConstraint>>,
    pub hierarchy: TableDefinition<TableHierarchy>,
    pub dropped: TableMetadata<Vec<DroppedAttribute>>,
    pub statistics: uqa_planner::ColumnStatistics,
    pub maintenance: StatisticsMaintenance,
}

impl MetadataInput {
    pub(super) fn new(properties: Budgeted<Header>) -> Self {
        Self {
            properties,
            last_completed: 0,
            active_slot: None,
            input: None,
            security: None,
            columns: None,
            checks: None,
            row_security: None,
            foreign_keys: None,
            keys: None,
            hierarchy: None,
            dropped: None,
            statistics: None,
            maintenance: None,
        }
    }

    pub(super) fn read(
        mut self,
        slot: u8,
        reader: &mut dyn Read,
        window: ImageDecodeWindow,
        control: &StorageReadControl,
    ) -> StorageBackendResult<(Self, bool)> {
        control.check()?;
        if let Some(active) = self.active_slot {
            if slot != active {
                return Err(invalid());
            }
        } else {
            if slot == 0 || slot <= self.last_completed {
                return Err(invalid());
            }
            if self.last_completed < REQUIRED_CORE_TABLE_METADATA_SLOTS
                && slot != self.last_completed + 1
            {
                return Err(invalid());
            }
            self.active_slot = Some(slot);
        }
        let complete = if (slot & OPTIONAL_TABLE_METADATA_SLOT_BIT) != 0 {
            super::drain_optional_step(reader, window, control)?
        } else {
            let mut input = match self.input.take() {
                Some(input) => input,
                None => DefinitionInput::new(slot, control)?,
            };
            let done = input.advance(&mut self, reader, window)?;
            if !done {
                self.input = Some(input);
            }
            done
        };
        control.check()?;
        if complete {
            self.active_slot = None;
            self.last_completed = slot;
        }
        Ok((self, complete))
    }

    pub(super) fn finish(self, control: &StorageReadControl) -> StorageBackendResult<Metadata> {
        control.check()?;
        if self.last_completed < REQUIRED_CORE_TABLE_METADATA_SLOTS
            || self.active_slot.is_some()
            || self.input.is_some()
        {
            return Err(invalid());
        }
        let (
            Some(security),
            Some(columns),
            Some(checks),
            Some(foreign_keys),
            Some(keys),
            Some(hierarchy),
            Some(dropped),
        ) = (
            self.security,
            self.columns,
            self.checks,
            self.foreign_keys,
            self.keys,
            self.hierarchy,
            self.dropped,
        )
        else {
            return Err(invalid());
        };
        let row_security = match (
            self.properties.properties.has_row_security,
            self.row_security,
        ) {
            (true, Some(value)) if !value.is_default() => value,
            (false, None) => TableDefinition::with_control(
                &TableRowSecurity::default(),
                &uqa_core::memory::ProductionControl::new(
                    control.memory(),
                    control.cancellation(),
                    control.cancellation(),
                ),
            )
            .map_err(sql_error)?,
            _ => return Err(invalid()),
        };
        let statistics = self.statistics.unwrap_or_default();
        let maintenance = self.maintenance.unwrap_or_default();
        let value = self.properties.try_map(|properties| {
            let value = Metadata {
                properties: properties.properties,
                fts_fields: properties.fts_fields,
                storage_options: properties.storage_options,
                array_name: properties.array_name,
                analyzer: properties.analyzer,
                security,
                columns,
                checks,
                row_security,
                foreign_keys,
                keys,
                hierarchy,
                dropped,
                statistics,
                maintenance,
            };
            control.check()?;
            Ok::<_, StorageBackendError>(value)
        })?;
        let (value, _header) = value.into_parts();
        Ok(value)
    }
}

pub(super) fn sql_error(error: uqa_sql::SQLError) -> StorageBackendError {
    uqa_execution::storage_errors::catalog_read_error("memory table image", error)
}

fn invalid() -> StorageBackendError {
    StorageBackendError::Other("incomplete or unordered memory table metadata".into())
}
