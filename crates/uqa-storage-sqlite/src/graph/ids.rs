//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Graph keys use unsigned order. SQLite stores their original bits in signed integer columns.

use crate::SQLiteError;
use rusqlite::{params_from_iter, types::Value as SQLValue, Connection};
use uqa_storage::GraphEntityFilter;

/// At most two indexed scans cover the unsigned suffix, including both integer endpoints.
pub(crate) fn ranges_after(after: Option<u64>) -> impl Iterator<Item = (i64, i64)> {
    let first = after.map_or(Some(0), |value| value.checked_add(1));
    let positive = first
        .filter(|id| *id <= i64::MAX.cast_unsigned())
        .map(|id| (id.cast_signed(), i64::MAX));
    let negative = first.map(|id| (id.max(i64::MIN.cast_unsigned()).cast_signed(), -1));
    positive.into_iter().chain(negative)
}

/// Both storage readers return each signed half in order. A complete result only needs to move the high half to the end.
pub(crate) fn unsigned_order<T>(rows: &mut [T], id: impl Fn(&T) -> u64) {
    let high = rows.partition_point(|row| id(row).cast_signed() < 0);
    rows.rotate_left(high);
}

pub(crate) fn order_memberships(rows: &mut [(String, u64, String)]) {
    for members in rows.chunk_by_mut(|a, b| a.0 == b.0 && a.2 == b.2) {
        unsigned_order(members, |row| row.1);
    }
}

pub(crate) fn order_snapshot(snapshot: &mut uqa_storage::GraphSnapshot) {
    unsigned_order(&mut snapshot.vertices, |row| row.vertex_id);
    unsigned_order(&mut snapshot.edges, |row| row.edge_id);
}

pub(crate) struct Selection {
    pub(crate) from: String,
    pub(crate) id: String,
    pub(crate) stored_id: String,
    pub(crate) values: Vec<SQLValue>,
}

impl Selection {
    pub(crate) fn page(
        mut self,
        conn: &Connection,
        filter: GraphEntityFilter<'_>,
        after: Option<u64>,
        limit: usize,
    ) -> Result<Vec<u64>, SQLiteError> {
        let sql = format!(
            "SELECT {id}, {stored} {from} AND {id} BETWEEN ? AND ? ORDER BY {id} LIMIT ?",
            id = self.id,
            stored = self.stored_id,
            from = self.from
        );
        let mut statement = conn.prepare_cached(&sql)?;
        let bindings = self.values.len();
        let mut ids = Vec::new();
        for (first, last) in ranges_after(after) {
            let remaining = limit - ids.len();
            if remaining == 0 {
                break;
            }
            self.values.truncate(bindings);
            self.values.extend([
                SQLValue::Integer(first),
                SQLValue::Integer(last),
                SQLValue::Integer(
                    i64::try_from(remaining)
                        .map_err(|e| SQLiteError::StorageBackend(e.to_string()))?,
                ),
            ]);
            let mut rows = statement.query(params_from_iter(&self.values))?;
            while let Some(row) = rows.next()? {
                let id = row.get::<_, i64>(0)?.cast_unsigned();
                if row.get::<_, Option<i64>>(1)?.is_none() {
                    return Err(SQLiteError::StorageBackend(format!(
                        "graph {:?} references missing {} {id}",
                        filter.graph,
                        filter.kind.as_str()
                    )));
                }
                ids.push(id);
            }
        }
        Ok(ids)
    }
}

pub(crate) fn maximum(
    conn: &Connection,
    table: &str,
    key: &str,
) -> Result<Option<u64>, SQLiteError> {
    let sql = format!("SELECT coalesce((SELECT max({key}) FROM \"{table}\" WHERE {key} < 0), (SELECT max({key}) FROM \"{table}\" WHERE {key} >= 0))");
    let maximum: Option<i64> = conn.query_row(&sql, [], |row| row.get(0))?;
    Ok(maximum.map(i64::cast_unsigned))
}
