//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Delete only revisions older than each retained predecessor; current materialization, heads and receipts stay intact.

use super::{admission, codec, native, PhysicalResult};
use rusqlite::{params, types::ValueRef, Connection};
use uqa_storage::mvcc::{
    CommitSequence, DatabaseId, ReclamationHorizon, VersionError, VersionReclamation,
};
use uqa_storage::read_control::StorageReadControl;

pub(super) fn reclaim(
    connection: &Connection,
    identity: DatabaseId,
    mapped: Option<native::NativeRecordNamespace>,
    oldest: Option<CommitSequence>,
    scope: VersionReclamation<'_>,
    control: &StorageReadControl,
) -> PhysicalResult<u64> {
    let _permit = admission::permit(connection, control)?;
    let transaction = admission::begin(connection, control)?;
    native::check_mapping(&transaction, mapped)?;
    let current = codec::header(&transaction, identity)?.sequence;
    let horizon = ReclamationHorizon::new(current, oldest)?;
    let mut removed = 0_u64;
    {
        let mut anchor = transaction.prepare_cached(
            "SELECT max(sequence) FROM _uqa_mvcc_version_metadata WHERE key = ?1 AND sequence <= ?2",
        )?;
        let mut delete = transaction.prepare_cached("DELETE FROM _uqa_mvcc_versions WHERE version_id IN (SELECT version_id FROM _uqa_mvcc_version_metadata WHERE key = ?1 AND sequence < ?2 ORDER BY sequence LIMIT 128)")?;
        // Stable heads yield only a cancellation point. A head keeps its primary key through this cursor. Marking an already visited tombstone and deleting its older versions are both idempotent if SQLite presents it again.
        let prefix = scope.record_prefix();
        let upper = crate::read_control::prefix_upper_bound(prefix, control)?;
        let upper_predicate = if upper.is_some() {
            "AND h.key < ?2"
        } else {
            ""
        };
        let mut heads = transaction.prepare_cached(&format!(
            "SELECT h.sequence, h.compacted, CASE WHEN
                EXISTS(SELECT 1 FROM _uqa_mvcc_version_metadata m WHERE m.key = h.key AND m.sequence < h.sequence)
                OR (h.compacted = 0 AND EXISTS(SELECT 1 FROM _uqa_mvcc_version_metadata m WHERE m.key = h.key AND m.sequence = h.sequence AND m.payload_length IS NULL))
                THEN h.key END FROM _uqa_mvcc_heads h WHERE h.key >= ?1 {upper_predicate} ORDER BY h.key",
        ))?;
        let mut rows = match upper.as_deref() {
            Some(end) => heads.query(params![prefix, end])?,
            None => heads.query([prefix])?,
        };
        while let Some(row) = rows.next()? {
            control.check().map_err(VersionError::from)?;
            let (head, compacted) = codec::decode_head(row)?;
            if matches!(row.get_ref(2)?, ValueRef::Null) {
                continue;
            }
            let key = codec::bytes(row, 2)?;
            let _bindings = crate::read_control::reserve_bindings(control, &[key])?;
            let cutoff = if compacted && head <= horizon.sequence() {
                Some(head.as_u64())
            } else {
                let mut rows = anchor.query(params![
                    key,
                    horizon.sequence().as_u64().to_be_bytes().as_slice()
                ])?;
                let row = rows.next()?.ok_or(VersionError::InvalidEncoding(
                    "missing reclamation anchor result",
                ))?;
                match row.get_ref(0)? {
                    rusqlite::types::ValueRef::Null => None,
                    _ => Some(codec::integer(codec::bytes(row, 0)?)?),
                }
            };
            let Some(cutoff) = cutoff else {
                continue;
            };
            let cutoff = horizon.anchor(CommitSequence::from_u64(cutoff))?;
            loop {
                control.cancellation().check().map_err(VersionError::from)?;
                let count =
                    delete.execute(params![key, cutoff.as_u64().to_be_bytes().as_slice()])?;
                removed =
                    removed
                        .checked_add(count as u64)
                        .ok_or(VersionError::InvalidEncoding(
                            "reclaimed version count overflow",
                        ))?;
                if count < 128 {
                    break;
                }
            }
            if !compacted && cutoff == head {
                compact_tombstone(&transaction, key, cutoff)?;
            }
        }
    }
    if let VersionReclamation::Database { oldest_metadata } = scope {
        if let Some(namespace) = mapped {
            let heaps =
                native::heap::reclaim(&transaction, namespace.0, horizon.sequence(), control)?;
            removed = removed
                .checked_add(heaps)
                .ok_or(VersionError::InvalidEncoding(
                    "reclaimed version count overflow",
                ))?;
        }
        super::runs::compact(&transaction, horizon.sequence(), control)?;
        super::backup_metadata::reclaim(&transaction, oldest_metadata, control)?;
    }
    admission::commit(transaction, control)?;
    Ok(removed)
}

fn compact_tombstone(
    connection: &Connection,
    key: &[u8],
    sequence: CommitSequence,
) -> PhysicalResult<()> {
    let sequence = sequence.as_u64().to_be_bytes();
    let changed = connection.prepare_cached("UPDATE _uqa_mvcc_heads SET compacted = 1 WHERE key = ?1 AND sequence = ?2 AND EXISTS(SELECT 1 FROM _uqa_mvcc_version_metadata WHERE key = ?1 AND sequence = ?2 AND payload_length IS NULL)")?.execute(params![key, sequence.as_slice()])?;
    if changed != 0 {
        connection.prepare_cached(
            "DELETE FROM _uqa_mvcc_versions WHERE version_id = (SELECT version_id FROM _uqa_mvcc_version_metadata WHERE key = ?1 AND sequence = ?2 AND payload_length IS NULL)",
        )?.execute(params![key, sequence.as_slice()])?;
    }
    Ok(())
}
