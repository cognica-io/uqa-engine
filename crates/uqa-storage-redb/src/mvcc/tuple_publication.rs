//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A statement prepares independent headers against a pinned read snapshot. Readers of a prepared key and competing writers can publish its prefix in one durable native transaction without waiting for the SQL producer.

use super::{
    codec, identifiers, physical_writer, read_u64, receipts, redb_error, RedbRecordStore, HEADS,
    METADATA, TRANSACTIONS,
};
use redb::{Database, ReadTransaction, ReadableDatabase, WriteTransaction};
use std::{
    ops::RangeInclusive,
    sync::{Arc, Mutex, MutexGuard},
};
use uqa_storage::{
    mvcc::{
        CommitSequence, DatabaseId, PreparedTupleRetirement, TupleRetirementEntries,
        TupleRetirementPublication, VersionError, VersionResult,
    },
    read_control::StorageReadControl,
};

/// Bound the work a competing reader can inherit and the count of resident preparations in a native writer. Each retained record also charges the producing query's byte allowance.
const MAX_RETIREMENTS_PER_WRITE: usize = 64;

#[derive(Default)]
pub(super) struct Publication(Mutex<State>);

#[derive(Default)]
struct State {
    pending: Option<Group>,
    committed: Option<RangeInclusive<CommitSequence>>,
}

#[derive(Default)]
struct Owner(Mutex<CommandState>);

enum CommandState {
    Open(Option<CommitSequence>),
    Finished,
    Failed(Arc<VersionError>),
}

impl Default for CommandState {
    fn default() -> Self {
        Self::Open(None)
    }
}

impl CommandState {
    fn published_through(&self) -> VersionResult<Option<CommitSequence>> {
        match self {
            Self::Open(sequence) => Ok(*sequence),
            Self::Finished => Err(VersionError::TransactionFinished),
            Self::Failed(error) => Err(VersionError::TupleRetirementFailed(Arc::clone(error))),
        }
    }
}

struct Group {
    owner: Arc<Owner>,
    database: Arc<Database>,
    identity: DatabaseId,
    snapshot: ReadTransaction,
    entries: TupleRetirementEntries,
    encoding: uqa_storage::mvcc::RecordEncodingBuffer,
    current: CommitSequence,
    capacity: usize,
    control: StorageReadControl,
}

pub(super) struct Command {
    store: RedbRecordStore,
    owner: Arc<Owner>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Group {
    fn new(command: &Command, control: &StorageReadControl) -> VersionResult<Self> {
        // Wait for the preceding writer's actual outcome before pinning the base. All subsequent writers publish this group under the same admission lock.
        let preceding = physical_writer(&command.store.database)?;
        let snapshot = command.store.database.begin_read().map_err(redb_error)?;
        drop(preceding);
        let metadata = snapshot.open_table(METADATA).map_err(redb_error)?;
        codec::validate_metadata(&metadata, command.store.identity)?;
        let current = CommitSequence::from_u64(read_u64(&metadata, "sequence")?);
        let ids = u64::MAX - read_u64(&metadata, "allocated")?;
        if ids == 0 {
            return Err(VersionError::TransactionIdsExhausted);
        }
        let slots = receipts::available_slots(
            &metadata,
            &snapshot.open_table(TRANSACTIONS).map_err(redb_error)?,
        )?;
        let capacity = usize::try_from(ids.min(slots))
            .unwrap_or(usize::MAX)
            .min(MAX_RETIREMENTS_PER_WRITE);
        Ok(Self {
            owner: Arc::clone(&command.owner),
            database: Arc::clone(&command.store.database),
            identity: command.store.identity,
            snapshot,
            entries: TupleRetirementEntries::new(control.memory()),
            encoding: uqa_storage::mvcc::RecordEncodingBuffer::new(control.memory()),
            current,
            capacity,
            control: control.for_durable_completion(),
        })
    }

    fn contains(&self, key: &[u8]) -> bool {
        self.entries.iter().any(|entry| entry.key() == key)
    }

    fn prepare(
        &mut self,
        retirement: &PreparedTupleRetirement,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        let next = self.current.successor()?;
        RedbRecordStore::validate_replacements(
            &self
                .snapshot
                .open_table(identifiers::TABLE)
                .map_err(redb_error)?,
            &self.snapshot.open_table(HEADS).map_err(redb_error)?,
            self.current,
            retirement.commit(),
            control,
        )?;
        self.encoding.reserve(super::heads::encoding_size(
            next,
            retirement.commit(),
            control,
        )?)?;
        self.entries.push(retirement.clone())?;
        self.current = next;
        Ok(())
    }

    fn publish(self) -> VersionResult<RangeInclusive<CommitSequence>> {
        let mut first = None;
        let transaction = physical_writer(&self.database)?;
        let (mut encoding, _memory) = self.encoding.into_parts();
        for entry in self.entries.iter() {
            let id = receipts::stage_allocation(self.identity, &transaction, true, |_| Ok(()))?;
            let (receipt, _) = RedbRecordStore::prepare_commit(
                &transaction,
                id,
                entry.commit(),
                &self.control,
                Some(&mut encoding),
            )?;
            first.get_or_insert(receipt.sequence);
        }
        transaction
            .commit()
            .map_err(|error| VersionError::AutonomousCommitIndeterminate(redb_error(error)))?;
        Ok(first.expect("only populated groups are published")..=self.current)
    }
}

impl State {
    fn publish(&mut self) -> VersionResult<()> {
        let Some(group) = self.pending.take() else {
            return Ok(());
        };
        if group.entries.is_empty() {
            return Ok(());
        }
        let owner = Arc::clone(&group.owner);
        match group.publish() {
            Ok(range) => {
                *lock(&owner.0) = CommandState::Open(Some(*range.end()));
                let first = self
                    .committed
                    .as_ref()
                    .filter(|earlier| {
                        earlier.end().successor().ok().as_ref() == Some(range.start())
                    })
                    .map_or(*range.start(), |earlier| *earlier.start());
                self.committed = Some(first..=*range.end());
                Ok(())
            }
            Err(error) => {
                let error = Arc::new(error);
                *lock(&owner.0) = CommandState::Failed(Arc::clone(&error));
                Err(VersionError::TupleRetirementFailed(error))
            }
        }
    }
}

impl Publication {
    pub(super) fn writer(&self, database: &Database) -> VersionResult<WriteTransaction> {
        let mut state = lock(&self.0);
        state.publish()?;
        physical_writer(database)
    }

    pub(super) fn observe(&self, key: &[u8]) -> VersionResult<()> {
        let mut state = lock(&self.0);
        if state
            .pending
            .as_ref()
            .is_some_and(|group| group.contains(key))
        {
            state.publish()?;
        }
        Ok(())
    }

    pub(super) fn committed(&self) -> Option<RangeInclusive<CommitSequence>> {
        lock(&self.0).committed.clone()
    }
}

impl Command {
    pub(super) fn open(store: &RedbRecordStore) -> Arc<Self> {
        Arc::new(Self {
            store: store.clone(),
            owner: Arc::default(),
        })
    }
}

impl TupleRetirementPublication for Command {
    fn published_through(&self) -> VersionResult<Option<CommitSequence>> {
        lock(&self.owner.0).published_through()
    }

    fn prepare(
        &self,
        retirement: &PreparedTupleRetirement,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        control.check()?;
        if retirement.database() != self.store.identity {
            return Err(VersionError::WrongDatabase);
        }
        let mut state = lock(&self.store.tuple_publication.0);
        self.published_through()?;
        if state.pending.as_ref().is_some_and(|group| {
            !Arc::ptr_eq(&group.owner, &self.owner) || group.contains(retirement.key())
        }) {
            state.publish()?;
        }
        if state.pending.is_none() {
            state.pending = Some(Group::new(self, control)?);
        }
        let group = state.pending.as_mut().expect("active native writer");
        group.prepare(retirement, control)?;
        if group.entries.len() == group.capacity {
            state.publish()?;
        }
        Ok(())
    }

    fn release_workspace(&self, previous: Option<CommitSequence>) -> VersionResult<bool> {
        let mut state = lock(&self.store.tuple_publication.0);
        if state.pending.as_ref().is_some_and(|group| {
            Arc::ptr_eq(&group.owner, &self.owner) && !group.entries.is_empty()
        }) {
            state.publish()?;
        }
        Ok(self.published_through()? != previous)
    }

    fn finish(&self) -> VersionResult<()> {
        let mut state = lock(&self.store.tuple_publication.0);
        if state
            .pending
            .as_ref()
            .is_some_and(|group| Arc::ptr_eq(&group.owner, &self.owner))
        {
            state.publish()?;
        }
        let mut owner = lock(&self.owner.0);
        if let CommandState::Failed(error) = &*owner {
            return Err(VersionError::TupleRetirementFailed(Arc::clone(error)));
        }
        *owner = CommandState::Finished;
        Ok(())
    }
}

impl Drop for Command {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}
