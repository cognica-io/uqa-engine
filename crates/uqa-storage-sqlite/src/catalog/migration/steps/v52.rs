//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::super::{Catalog, Result};

impl Catalog {
    pub(crate) fn add_document_tuple_location(connection: &rusqlite::Connection) -> Result<()> {
        let columns = Self::table_columns(connection, "_documents")?.unwrap_or_default();
        if !columns.contains_key("tuple_location") {
            connection.execute_batch("ALTER TABLE _documents ADD COLUMN tuple_location BLOB CHECK (tuple_location IS NULL OR (typeof(tuple_location) = 'blob' AND length(tuple_location) = 6))")?;
        }
        Ok(())
    }
}
