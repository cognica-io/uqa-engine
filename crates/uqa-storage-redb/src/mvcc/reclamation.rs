//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Reclaim predecessor histories under common snapshot admission and one physical writer.

use super::{codec, RedbRecordStore, HEADS, METADATA, VERSIONS};
use crate::error::redb_error;
use redb::ReadableTable;
use uqa_storage::mvcc::{
    CommitSequence, ReclamationHorizon, VersionError, VersionReclamation, VersionResult,
};
use uqa_storage::read_control::StorageReadControl;

pub(super) fn reclaim(
    store: &RedbRecordStore,
    oldest: Option<CommitSequence>,
    scope: VersionReclamation<'_>,
    control: &StorageReadControl,
) -> VersionResult<u64> {
    control.cancellation().check()?;
    let transaction = store.writer()?;
    let mut removed = 0_u64;
    {
        let metadata = transaction.open_table(METADATA).map_err(redb_error)?;
        codec::validate_metadata(&metadata, store.history.identity)?;
        let current = CommitSequence::from_u64(codec::read_u64(&metadata, "sequence")?);
        let horizon = ReclamationHorizon::new(current, oldest)?;
        let heads = transaction.open_table(HEADS).map_err(redb_error)?;
        let mut versions = transaction.open_table(VERSIONS).map_err(redb_error)?;
        let mut fingerprints = transaction
            .open_table(super::image_fingerprints::TABLE)
            .map_err(redb_error)?;
        let mut bodies = None;
        let prefix = scope.record_prefix();
        for entry in heads.range(prefix..).map_err(redb_error)? {
            control.cancellation().check()?;
            let (key, head) = entry.map_err(redb_error)?;
            let key = key.value();
            if !key.starts_with(prefix) {
                break;
            }
            let head = super::heads::RecordHead::decode(head.value())?;
            let cutoff = if head.inline.is_some() && head.revision <= horizon.sequence().as_u64() {
                Some(head.revision)
            } else {
                versions
                    .range((key, 0)..=(key, horizon.sequence().as_u64()))
                    .map_err(redb_error)?
                    .next_back()
                    .transpose()
                    .map_err(redb_error)?
                    .map(|(key, _)| key.value().1)
            };
            let Some(cutoff) = cutoff else {
                continue;
            };
            let cutoff = horizon.anchor(CommitSequence::from_u64(cutoff))?.as_u64();
            loop {
                control.cancellation().check()?;
                let obsolete = versions
                    .range((key, 0)..(key, cutoff))
                    .map_err(redb_error)?
                    .next()
                    .transpose()
                    .map_err(redb_error)?
                    .map(|(key, _)| key.value().1);
                let Some(obsolete) = obsolete else {
                    break;
                };
                let previous = versions
                    .remove((key, obsolete))
                    .map_err(redb_error)?
                    .expect("selected obsolete version");
                super::large_values::Writer::release(&transaction, &mut bodies, previous.value())?;
                fingerprints.remove((key, obsolete)).map_err(redb_error)?;
                removed = removed.checked_add(1).ok_or(VersionError::InvalidEncoding(
                    "reclaimed version count overflow",
                ))?;
            }
        }
    }
    if let VersionReclamation::Database { oldest_metadata } = scope {
        super::backup_metadata::reclaim(&transaction, oldest_metadata, control)?;
    }
    control.cancellation().check()?;
    transaction.commit().map_err(redb_error)?;
    Ok(removed)
}
