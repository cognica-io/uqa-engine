//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::super::{Catalog, Result};

impl Catalog {
    pub(crate) fn add_document_index_root(connection: &rusqlite::Connection) -> Result<()> {
        let columns = Self::table_columns(connection, "_documents")?.unwrap_or_default();
        if !columns.contains_key("tuple_index_root") {
            connection.execute_batch(&format!(
                "ALTER TABLE _documents ADD COLUMN tuple_index_root INTEGER CHECK (tuple_index_root IS NULL OR (typeof(tuple_index_root) = 'integer' AND tuple_index_root BETWEEN 1 AND {}))",
                uqa_storage::TupleLocation::MAX_OFFSET
            ))?;
        }
        Ok(())
    }
}
