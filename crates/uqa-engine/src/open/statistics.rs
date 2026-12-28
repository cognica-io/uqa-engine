//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Schema and column-statistics restoration and decoupled extension lifecycle helpers.

use super::{BTreeMap, CatalogFacade, Engine, StorageBackendError, StorageBackendResult};
use uqa_planner::stored_column_statistics::{
    extensions_metadata_key, remove_column_in_extensions, rename_column_in_extensions,
    restore_table_statistics, ExtensionsEdit, StoredColumnStats, StoredColumnStatsError,
};

fn stored_stats_error(error: StoredColumnStatsError) -> StorageBackendError {
    match error {
        StoredColumnStatsError::Json(error) => StorageBackendError::Serde(error),
        StoredColumnStatsError::Resource(error) => error.into(),
        error => StorageBackendError::Other(error.to_string()),
    }
}

impl Engine {
    pub(super) fn restore_schemas_from_catalog(
        &self,
        catalog: &dyn CatalogFacade,
        mode: super::CatalogRestoreMode,
    ) -> StorageBackendResult<()> {
        let roles = self.durable.roles.read();
        let schemas = uqa_execution::schema::namespaces::restoration::restore_with_locations(
            catalog,
            &roles,
            mode.allows_migration(),
            || {
                uqa_execution::schema::namespaces::SchemaSecurityCatalog::allocate_namespace_location(self)
            },
        )?;
        drop(roles);
        *self.durable.schemas.write() = schemas;
        Ok(())
    }

    pub(crate) fn load_column_stats_from_catalog(
        catalog: &dyn CatalogFacade,
        table_name: &str,
        object_id: [u8; 16],
    ) -> StorageBackendResult<uqa_planner::ColumnStatistics> {
        let mut out = BTreeMap::new();
        for row in catalog.load_column_stats(table_name)? {
            let statistics = StoredColumnStats {
                column_name: &row.column_name,
                distinct_count: row.distinct_count,
                null_count: row.null_count,
                min_value: row.min_value.as_deref(),
                max_value: row.max_value.as_deref(),
                row_count: row.row_count,
                histogram_json: &row.histogram_json,
                mcv_values_json: &row.mcv_values_json,
                mcv_frequencies_json: &row.mcv_frequencies_json,
            }
            .decode()
            .map_err(stored_stats_error)?;
            out.insert(row.column_name, statistics);
        }
        if let Some(ext_json) = catalog.get_metadata(&extensions_metadata_key(table_name))? {
            return restore_table_statistics(out, object_id, &ext_json).map_err(stored_stats_error);
        }
        Ok(out.into())
    }

    pub(crate) fn delete_table_statistics_metadata(
        catalog: &dyn CatalogFacade,
        table_name: &str,
    ) -> StorageBackendResult<()> {
        catalog.delete_metadata(&extensions_metadata_key(table_name))?;
        catalog.delete_metadata(&crate::statistics::MaintenanceState::key(table_name))
    }

    pub(crate) fn rename_table_statistics_metadata(
        catalog: &dyn CatalogFacade,
        from: &str,
        to: &str,
    ) -> StorageBackendResult<()> {
        if from == to {
            return Ok(());
        }
        for key in [
            extensions_metadata_key,
            crate::statistics::MaintenanceState::key,
        ] {
            let old_key = key(from);
            if let Some(value) = catalog.get_metadata(&old_key)? {
                catalog.set_metadata(&key(to), &value)?;
                catalog.delete_metadata(&old_key)?;
            }
        }
        Ok(())
    }

    pub(crate) fn rename_column_stats_extensions(
        catalog: &dyn CatalogFacade,
        table_name: &str,
        object_id: [u8; 16],
        from: &str,
        to: &str,
    ) -> StorageBackendResult<()> {
        let key = extensions_metadata_key(table_name);
        let Some(ext_json) = catalog.get_metadata(&key)? else {
            return Ok(());
        };
        match rename_column_in_extensions(&ext_json, object_id, from, to)
            .map_err(stored_stats_error)?
        {
            ExtensionsEdit::Unchanged => Ok(()),
            ExtensionsEdit::Updated(updated) => catalog.set_metadata(&key, &updated),
            ExtensionsEdit::Delete => catalog.delete_metadata(&key),
        }
    }

    pub(crate) fn drop_column_stats_extensions(
        catalog: &dyn CatalogFacade,
        table_name: &str,
        object_id: [u8; 16],
        column: &str,
    ) -> StorageBackendResult<()> {
        let key = extensions_metadata_key(table_name);
        let Some(ext_json) = catalog.get_metadata(&key)? else {
            return Ok(());
        };
        match remove_column_in_extensions(&ext_json, object_id, column)
            .map_err(stored_stats_error)?
        {
            ExtensionsEdit::Unchanged => Ok(()),
            ExtensionsEdit::Updated(updated) => catalog.set_metadata(&key, &updated),
            ExtensionsEdit::Delete => catalog.delete_metadata(&key),
        }
    }
}
