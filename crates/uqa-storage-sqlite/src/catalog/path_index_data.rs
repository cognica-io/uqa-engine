//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bounded physical path-index records; no reachability map is loaded at open.

use super::native::graph::paths;
use super::{Catalog, Result, SQLiteError};
use rusqlite::{params, OptionalExtension};
use uqa_storage::MAX_GRAPH_ID_PAGE;
pub(super) mod pairs;

impl Catalog {
    pub(crate) const PATH_PAIRS_SQL: &str = "CREATE TABLE _graph_path_pairs (index_key TEXT NOT NULL, sequence_key TEXT NOT NULL, source_id INTEGER NOT NULL, target_id INTEGER NOT NULL, PRIMARY KEY(index_key, sequence_key, source_id, target_id)) WITHOUT ROWID";

    /// Rebuild the path-pair primary key so both endpoint columns accept the signed `INTEGER` representation of every 64-bit graph ID.
    pub(crate) fn upgrade_path_pair_ids(conn: &rusqlite::Connection) -> Result<()> {
        if !super::table_exists(conn, "_graph_path_pairs")? {
            conn.execute_batch(Self::PATH_PAIRS_SQL)?;
            return Ok(());
        }
        // Keep referring triggers bound to the original table name. Stage in the database file so compressed connections with temp_store=MEMORY can also migrate large path indexes.
        conn.execute_batch("CREATE TABLE main._uqa_path_pair_copy AS SELECT index_key, sequence_key, source_id, target_id FROM main._graph_path_pairs; DROP TABLE main._graph_path_pairs")?;
        conn.execute_batch(Self::PATH_PAIRS_SQL)?;
        conn.execute_batch("INSERT INTO main._graph_path_pairs SELECT index_key, sequence_key, source_id, target_id FROM main._uqa_path_pair_copy; DROP TABLE main._uqa_path_pair_copy")?;
        Ok(())
    }
}

impl Catalog {
    /// The physical graph identity remains usable when reachability data was invalidated.
    pub fn path_index_graph(&self, index: &str) -> Result<Option<String>> {
        if let Some(owner) = self.read_native(|snapshot| paths::recorded_graph(snapshot, index))? {
            return Ok(owner);
        }
        self.conn.with(|c| Self::path_index_graph_on(c, index))
    }

    pub(super) fn path_index_graph_on(
        c: &rusqlite::Connection,
        index: &str,
    ) -> Result<Option<String>> {
        Ok(c.query_row(
            "SELECT graph_name FROM _graph_path_index_state WHERE index_key = ?1",
            [index],
            |row| row.get(0),
        )
        .optional()?)
    }

    pub(super) fn register_named_graph_on(c: &rusqlite::Connection, graph: &str) -> Result<()> {
        if Self::named_graph_exists_on(c, graph)? {
            return Ok(());
        }
        // The open upper bound is the binary successor of the literal "::" suffix.
        let mut definitions = c.prepare_cached(
            "SELECT graph_name FROM _path_indexes
             WHERE graph_name >= (?1 || '::') AND graph_name < (?1 || ':;')
             ORDER BY graph_name",
        )?;
        let mut recorded = c.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM _graph_path_index_state WHERE index_key = ?1)",
        )?;
        // Only a completed build owns a validity definition. This row records the graph alone.
        let mut retain = c.prepare_cached(
            "INSERT INTO _graph_path_index_state(index_key, graph_name, definition_json, valid)
             VALUES (?1, ?2, '[]', 0)",
        )?;
        let mut rows = definitions.query([graph])?;
        while let Some(row) = rows.next()? {
            let key = super::native::string_ref(row.get_ref(0)?)?;
            if let Some(owner) = uqa_storage::catalog::path_index::owner_before_graph_creation(
                key,
                graph,
                || {
                    recorded
                        .query_row([key], |row| row.get(0))
                        .map_err(|e| SQLiteError::from(e).into())
                },
                |candidate| Self::named_graph_exists_on(c, candidate).map_err(Into::into),
            )? {
                retain.execute(params![key, owner])?;
            }
        }
        c.execute("INSERT INTO _named_graphs(name) VALUES (?1)", [graph])?;
        Ok(())
    }

    pub fn drop_graph_path_indexes(&self, graph: &str) -> Result<()> {
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                super::native::graph::lifecycle::remove_paths(snapshot, batch, graph)
            })?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with_mut(|c| {
            let tx = c.savepoint()?;
            Self::drop_graph_path_indexes_on(&tx, graph)?;
            tx.commit()?;
            Ok(())
        })
    }

    pub(super) fn drop_graph_path_indexes_on(c: &rusqlite::Connection, graph: &str) -> Result<()> {
        let mut next = c.prepare_cached(
            "SELECT graph_name FROM _path_indexes WHERE graph_name > ?1 ORDER BY graph_name LIMIT 1",
        )?;
        let mut delete = c.prepare_cached("DELETE FROM _path_indexes WHERE graph_name = ?1")?;
        let mut key: Option<String> = c
            .query_row(
                "SELECT graph_name FROM _path_indexes ORDER BY graph_name LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        while let Some(current) = key {
            key = next.query_row([&current], |row| row.get(0)).optional()?;
            if uqa_storage::catalog::path_index::belongs_to(
                &current,
                graph,
                || Self::path_index_graph_on(c, &current).map_err(Into::into),
                |candidate| Self::named_graph_exists_on(c, candidate).map_err(Into::into),
            )? {
                delete.execute([&current])?;
            }
        }
        Ok(())
    }

    pub fn clear_path_index_data(&self, index: &str) -> Result<()> {
        if self
            .conn
            .with_native_write(|snapshot, batch| paths::clear(snapshot, batch, index))?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with_mut(|conn| {
            let checkpoint = conn.savepoint()?;
            checkpoint.execute(
                "DELETE FROM _graph_path_pairs WHERE index_key = ?1",
                [index],
            )?;
            checkpoint.execute(
                "DELETE FROM _graph_path_index_state WHERE index_key = ?1",
                [index],
            )?;
            checkpoint.commit()?;
            Ok(())
        })
    }
    pub fn save_path_index_pairs(
        &self,
        index: &str,
        sequence: &str,
        pairs: &[(u64, u64)],
    ) -> Result<()> {
        if pairs.len() > MAX_GRAPH_ID_PAGE {
            return Err(SQLiteError::StorageBackend(
                "path index batch exceeds the bounded page size".into(),
            ));
        }
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                paths::save_pairs(snapshot, batch, index, sequence, pairs)
            })?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with_mut(|conn| {
            let checkpoint = conn.savepoint()?;
            {
                let mut statement = checkpoint.prepare_cached("INSERT INTO _graph_path_pairs(index_key, sequence_key, source_id, target_id) VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING")?;
                for &(source, target) in pairs { statement.execute(params![index, sequence, source.cast_signed(), target.cast_signed()])?; }
            }
            checkpoint.commit()?;
            Ok(())
        })
    }
    pub fn finish_path_index_data(&self, index: &str, graph: &str, definition: &str) -> Result<()> {
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                paths::finish(snapshot, batch, index, graph, definition)
            })?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with(|conn| {
            let written = conn.execute("INSERT INTO _graph_path_index_state(index_key, graph_name, definition_json, valid) SELECT ?1, ?2, ?3, 1 WHERE EXISTS(SELECT 1 FROM _path_indexes WHERE graph_name = ?1 AND label_sequences = ?3) ON CONFLICT(index_key) DO UPDATE SET graph_name = excluded.graph_name, definition_json = excluded.definition_json, valid = 1", params![index, graph, definition])?;
            if written == 0 { return Err(SQLiteError::StorageBackend(format!("path index {index:?} definition changed during build"))); }
            Ok(())
        })
    }
    pub fn path_index_data_is_current(&self, index: &str, definition: &str) -> Result<bool> {
        if let Some(current) =
            self.read_native(|snapshot| paths::current(snapshot, index, definition))?
        {
            return Ok(current);
        }
        self.conn.with(|conn| Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM _graph_path_index_state WHERE index_key = ?1 AND definition_json = ?2 AND valid = 1)", params![index, definition], |row| row.get(0))?))
    }
    pub fn path_index_pairs(
        &self,
        index: &str,
        sequence: &str,
        after: Option<(u64, u64)>,
        limit: usize,
    ) -> Result<Vec<(u64, u64)>> {
        uqa_storage::catalog::validate_graph_page(limit)
            .map_err(|error| SQLiteError::StorageBackend(error.to_string()))?;
        if let Some(pairs) =
            self.read_native(|snapshot| paths::pairs(snapshot, index, sequence, after, limit))?
        {
            return Ok(pairs);
        }
        self.conn
            .with(|conn| pairs::sqlite_page(conn, index, sequence, after, limit))
    }
}
