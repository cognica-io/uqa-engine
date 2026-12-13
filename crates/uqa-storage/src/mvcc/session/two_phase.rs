//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Capture after binding graph, vector and other typed effects. Restore
//! through the ordinary private record index and commit preconditions.

use super::{no_transaction, VersionedKeyValueStore};
use crate::{
    mvcc::{
        commit::RecordWriteKind, CommitSequence, CommittedRecordSnapshot, DatabaseId,
        PreparedRecordCommit, PrivateRecordChanges, VersionError, VersionResult,
    },
    read_control::StorageReadControl,
    two_phase::{Condition, Predecessor, RecordSet, Replacement, TwoPhaseSession},
    StorageBackendResult,
};

impl TwoPhaseSession for VersionedKeyValueStore {
    fn capture_prepared_records(&self) -> StorageBackendResult<RecordSet> {
        let mut active = self.active.lock();
        let transaction = active.as_mut().ok_or_else(no_transaction)?;
        let control = self.write_control();
        transaction.prepare_commit(&*self.persistence, &control)?;
        let current = self
            .persistence
            .snapshot(&control)
            .map_err(VersionError::into_storage_error)?;
        capture(
            self.persistence.database_id(),
            transaction.resolved_records(),
            &transaction.changes,
            current.as_ref(),
            &control,
        )
        .map_err(VersionError::into_storage_error)
    }

    fn stage_prepared_records(&self, records: &RecordSet) -> StorageBackendResult<()> {
        let mut active = self.active.lock();
        let transaction = active.as_mut().ok_or_else(no_transaction)?;
        let control = self.write_control();
        transaction
            .atomic(|transaction| {
                let current = transaction.committed_snapshot();
                let database = self.persistence.database_id();
                for (dependency, condition) in records.requirements.iter().enumerate() {
                    let expected = condition.predecessor.expected(records.database, database);
                    let actual = revision(&*current, &condition.key, &control)?;
                    if actual != expected {
                        return Err(VersionError::ReadConflict {
                            dependency,
                            expected,
                            actual,
                        });
                    }
                    transaction.require_unchanged(&condition.key, &control)?;
                }
                for (mutation, record) in records.replacements.iter().enumerate() {
                    let (condition, value) = match record {
                        Replacement::Marker { key, value } => {
                            transaction.write_record(
                                key,
                                Some(value),
                                RecordWriteKind::Marker,
                                &control,
                            )?;
                            continue;
                        }
                        Replacement::Conditional { condition, value } => (condition, value),
                    };
                    let key = &condition.key;
                    let expected = condition.predecessor.expected(records.database, database);
                    let actual = revision(&*current, key, &control)?;
                    if actual != expected {
                        return Err(VersionError::WriteConflict {
                            mutation,
                            expected,
                            actual,
                        });
                    }
                    transaction.replace(key, value.as_deref(), &control)?;
                }
                Ok(())
            })
            .map_err(VersionError::into_storage_error)
    }
}

fn revision(
    current: &dyn CommittedRecordSnapshot,
    key: &[u8],
    control: &StorageReadControl,
) -> VersionResult<Option<CommitSequence>> {
    Ok(current
        .metadata(key, control)?
        .and_then(|record| record.revision))
}

impl Predecessor {
    fn observe(
        current: &dyn CommittedRecordSnapshot,
        key: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<Self> {
        let Some(record) = current.metadata(key, control)? else {
            return Ok(Self::Absent);
        };
        let sequence = record
            .revision
            .ok_or(VersionError::InvalidEncoding(
                "committed predecessor has no revision",
            ))?
            .as_u64();
        Ok(if record.live {
            Self::Live(sequence)
        } else {
            Self::Deleted(sequence)
        })
    }

    fn expected(self, source: [u8; 16], current: DatabaseId) -> Option<CommitSequence> {
        match self {
            Self::Absent => None,
            Self::Deleted(_) if source != current.as_bytes() => None,
            Self::Live(sequence) | Self::Deleted(sequence) => {
                Some(CommitSequence::from_u64(sequence))
            }
        }
    }
}

fn capture(
    database: DatabaseId,
    prepared: &PreparedRecordCommit,
    private: &PrivateRecordChanges,
    current: &dyn CommittedRecordSnapshot,
    control: &StorageReadControl,
) -> VersionResult<RecordSet> {
    prepared.validate_snapshot(current.sequence())?;
    prepared.validate(control, |key| revision(current, key, control))?;
    let requirements = prepared
        .required_keys()
        .fold((0_usize, 0_usize), |(count, bytes), key| {
            (count + 1, bytes.saturating_add(key.len()))
        });
    let bytes = usize::try_from(prepared.record_bytes())
        .unwrap_or(usize::MAX)
        .saturating_add(std::mem::size_of::<Replacement>().saturating_mul(prepared.len()))
        .saturating_add(std::mem::size_of::<Condition>().saturating_mul(requirements.0))
        .saturating_add(requirements.1);
    let memory = control.memory().reserve(bytes)?;
    let mut records = RecordSet {
        database: database.as_bytes(),
        replacements: Vec::with_capacity(prepared.len()),
        requirements: Vec::with_capacity(requirements.0),
        _memory: Some(memory),
    };
    for key in prepared.required_keys() {
        records.requirements.push(Condition {
            key: key.to_vec(),
            predecessor: Predecessor::observe(current, key, control)?,
        });
    }
    let mut writes = prepared.writes();
    while let Some(write) = writes.next(control)? {
        // Resolution has already validated this revision. Keep the original
        // mutation kind so a later COMMIT can rebase a mergeable marker again.
        let key = write.key().to_vec();
        let change = if private.write_kind(&key, control)? == Some(RecordWriteKind::Marker) {
            Replacement::Marker {
                key,
                value: write
                    .value()
                    .ok_or(VersionError::InvalidEncoding(
                        "missing prepared revision marker",
                    ))?
                    .to_vec(),
            }
        } else {
            Replacement::Conditional {
                condition: Condition {
                    predecessor: Predecessor::observe(current, &key, control)?,
                    key,
                },
                value: write.value().map(<[u8]>::to_vec),
            }
        };
        records.replacements.push(change);
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_tombstones_lose_their_revision_when_a_backup_starts_a_new_history() {
        let source = DatabaseId::from_bytes([1; 16]);
        let target = crate::mvcc::DatabaseRestore::new(source).unwrap().target();
        let seq = CommitSequence::from_u64(12);
        for (previous, original, restored) in [
            (Predecessor::Absent, None, None),
            (Predecessor::Deleted(seq.as_u64()), Some(seq), None),
            (Predecessor::Live(seq.as_u64()), Some(seq), Some(seq)),
        ] {
            assert_eq!(previous.expected(source.as_bytes(), source), original);
            assert_eq!(previous.expected(source.as_bytes(), target), restored);
        }
    }
}
