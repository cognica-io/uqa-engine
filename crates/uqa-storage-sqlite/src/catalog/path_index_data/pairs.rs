//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Walk the composite path index in unsigned (source, target) order using bounded signed index ranges.

use super::Result;
use crate::graph::ids::ranges_after;
use rusqlite::{params, Connection, OptionalExtension};

pub(in crate::catalog) fn page(
    after: Option<(u64, u64)>,
    limit: usize,
    mut next_source: impl FnMut(i64, i64) -> Result<Option<i64>>,
    mut targets: impl FnMut(i64, i64, i64, usize, &mut Vec<(u64, u64)>) -> Result<()>,
) -> Result<Vec<(u64, u64)>> {
    let mut rows = Vec::new();
    let mut previous = after.map(|pair| pair.0);
    let mut current = after.map(|(source, target)| (source, Some(target)));
    while rows.len() < limit {
        let (source, target) = if let Some(pair) = current.take() {
            pair
        } else {
            let mut found = None;
            for (first, last) in ranges_after(previous) {
                if let Some(id) = next_source(first, last)? {
                    found = Some(id.cast_unsigned());
                    break;
                }
            }
            let Some(source) = found else { break };
            (source, None)
        };
        for (first, last) in ranges_after(target) {
            let remaining = limit - rows.len();
            if remaining == 0 {
                break;
            }
            targets(source.cast_signed(), first, last, remaining, &mut rows)?;
        }
        previous = Some(source);
    }
    Ok(rows)
}

pub(super) fn sqlite_page(
    conn: &Connection,
    index: &str,
    sequence: &str,
    after: Option<(u64, u64)>,
    limit: usize,
) -> Result<Vec<(u64, u64)>> {
    let mut source = conn.prepare_cached("SELECT source_id FROM _graph_path_pairs WHERE index_key=?1 AND sequence_key=?2 AND source_id BETWEEN ?3 AND ?4 ORDER BY source_id LIMIT 1")?;
    let mut targets = conn.prepare_cached("SELECT target_id FROM _graph_path_pairs WHERE index_key=?1 AND sequence_key=?2 AND source_id=?3 AND target_id BETWEEN ?4 AND ?5 ORDER BY target_id LIMIT ?6")?;
    page(
        after,
        limit,
        |first, last| {
            Ok(source
                .query_row(params![index, sequence, first, last], |r| {
                    r.get::<_, i64>(0)
                })
                .optional()?)
        },
        |source, first, last, remaining, rows| {
            let remaining = i64::try_from(remaining).expect("validated path page limit");
            let mut result =
                targets.query(params![index, sequence, source, first, last, remaining])?;
            while let Some(row) = result.next()? {
                rows.push((
                    source.cast_unsigned(),
                    row.get::<_, i64>(0)?.cast_unsigned(),
                ));
            }
            Ok(())
        },
    )
}
