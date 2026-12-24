//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database vacuum owns physical removal. Its snapshot admission covers both
//! the marker lookup and all deletions in the same SQLite transaction.

use super::super::{capture::Capture, decode_row, projection, queue};
use super::{
    address, invalid, owners, physical, Family, NativeRecordIdentity,
    PhysicalResult, LAYOUT,
};
use crate::mvcc::{codec, runs};
use rusqlite::{params, types::ValueRef, Connection};
use uqa_storage::{
    mvcc::{CommitSequence, VersionError},
    read_control::StorageReadControl,
};

pub(in crate::mvcc) fn reclaim(
    connection: &Connection,
    horizon: CommitSequence,
    control: &StorageReadControl,
) -> PhysicalResult<u64> {
    let mut removed = 0u64;
    let capture = Capture::retiring(connection, control)?;
    capture.resolve(physical::visit(connection, &LAYOUT, control, |row| {
        let owner = owners::embedded_owner(LAYOUT.embedded_owner_columns().expect("heap owner"), row)?;
        let marker = NativeRecordIdentity::new(Family::RetiredHeaps, owner)?.encode_key(&[], control)?;
        let retired = codec::head(connection, &marker)?.ok_or_else(|| invalid("heap retirement lacks history"))?;
        if retired > horizon {
            return Ok(());
        }
        let name = row[0].as_str().map_err(|_| invalid("invalid retired table name"))?;
        let active = owners::lookup(connection, row[0], control)?;
        if active == Some(owner) {
            return Err(invalid("cannot reclaim an active native heap").into());
        }
        // The first retirement of a name detached its original unsuffixed
        // projection. It precedes every other eligible retirement of this name.
        let slot = address(connection, name, owner)?.ok_or_else(|| invalid("missing retired heap address"))?;
        for family in projection::ORDER.into_iter().rev().filter(|f| f.heap_projection()) {
            control.check().map_err(VersionError::from)?;
            let prefix = NativeRecordIdentity::new(family, owner)?.encode_prefix(&[], control)?;
            let count = remove_history(connection, &prefix, control)?;
            removed = removed.checked_add(count).ok_or_else(|| invalid("reclaimed heap count overflow"))?;
            let sql = format!("DELETE FROM {} WHERE table_name IN (?1, ?2)", family.layout().table);
            connection.prepare_cached(&sql)?.execute(params![name, slot])?;
        }
        // Retain a single witness while the name is using a generation address.
        // After drop the last witness can disappear with the last old projection.
        let another: bool = connection.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM _uqa_mvcc_native_retired_heaps WHERE name = ?1 AND (object_id, storage_generation) != (?2, ?3))"
        )?.query_row(params![name, row[1].as_blob().expect("validated owner"), row[2].as_blob().expect("validated owner")], |r| r.get(0))?;
        if active.is_none() || another {
            let key = physical::physical_key(&LAYOUT, row, control)?;
            physical::remove(connection, &LAYOUT, &key, control)?;
            runs::extract(connection, &marker, control)?;
            connection.prepare_cached("DELETE FROM _uqa_mvcc_versions WHERE version_id IN (SELECT version_id FROM _uqa_mvcc_version_metadata WHERE key = ?1)")?.execute([&*marker])?;
            connection.prepare_cached("DELETE FROM _uqa_mvcc_heads WHERE key = ?1")?.execute([&*marker])?;
        }
        queue::visit(connection, "_uqa_mvcc_native_changes", "1", control, |family, key| {
            let parts = decode_row(key, family.layout().primary_key.len(), control)?;
            if family == Family::RetiredHeaps && *parts == *row {
                return Ok(());
            }
            if !family.heap_projection() || ![row[0], ValueRef::Text(slot.as_bytes())].contains(&parts[0]) {
                return Err(invalid("heap reclamation affected another projection").into());
            }
            Ok(())
        })?;
        connection.execute("DELETE FROM _uqa_mvcc_native_changes", [])?;
        Ok(())
    }))?;
    Ok(removed)
}

fn remove_history(
    connection: &Connection,
    prefix: &[u8],
    control: &StorageReadControl,
) -> PhysicalResult<u64> {
    let end = crate::read_control::prefix_upper_bound(prefix, control)?
        .ok_or_else(|| invalid("invalid heap prefix"))?;
    let range = params![prefix, &*end];
    runs::extract(connection, prefix, control)?;
    connection
        .prepare_cached("DELETE FROM _uqa_mvcc_runs WHERE first_key >= ?1 AND last_key < ?2")?
        .execute(range)?;
    let count = connection.prepare_cached("DELETE FROM _uqa_mvcc_versions WHERE version_id IN (SELECT version_id FROM _uqa_mvcc_version_metadata WHERE key >= ?1 AND key < ?2)")?.execute(range)?;
    connection
        .prepare_cached("DELETE FROM _uqa_mvcc_heads WHERE key >= ?1 AND key < ?2")?
        .execute(range)?;
    Ok(count as u64)
}
