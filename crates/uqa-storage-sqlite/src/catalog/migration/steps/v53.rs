//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::super::{Catalog, Result};

impl Catalog {
    pub(crate) fn add_document_tuple_command(connection: &rusqlite::Connection) -> Result<()> {
        let columns = Self::table_columns(connection, "_documents")?.unwrap_or_default();
        if !columns.contains_key("tuple_command_id") {
            connection.execute_batch(&format!(
                "ALTER TABLE _documents ADD COLUMN tuple_command_id INTEGER CHECK (tuple_command_id IS NULL OR (typeof(tuple_command_id) = 'integer' AND tuple_command_id BETWEEN 0 AND {}))",
                u32::MAX
            ))?;
        }
        Ok(())
    }
}
