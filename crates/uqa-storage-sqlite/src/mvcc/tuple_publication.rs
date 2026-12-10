//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publish each prepared header to the WAL so independent processes can read it. The first observer of a prefix and the end of its command both synchronize it before returning.

use parking_lot::Mutex;
use std::sync::Arc;
use uqa_storage::{
    mvcc::{
        CommitSequence, PreparedTupleRetirement, TupleRetirementPublication, VersionError,
        VersionResult,
    },
    read_control::StorageReadControl,
};

use super::{write::Durability, SQLiteRecordStore};

pub(super) struct Command {
    store: SQLiteRecordStore,
    state: Mutex<State>,
}

enum State {
    Open(Option<(CommitSequence, StorageReadControl)>),
    Indeterminate(Arc<VersionError>, StorageReadControl),
    Finished,
}

impl State {
    fn prefix(&self) -> VersionResult<Option<CommitSequence>> {
        match self {
            Self::Open(prefix) => Ok(prefix.as_ref().map(|(sequence, _)| *sequence)),
            Self::Indeterminate(error, _) => {
                Err(VersionError::TupleRetirementFailed(Arc::clone(error)))
            }
            Self::Finished => Err(VersionError::TransactionFinished),
        }
    }
}

impl Command {
    pub(super) fn new(store: SQLiteRecordStore) -> Self {
        Self {
            store,
            state: Mutex::new(State::Open(None)),
        }
    }
}

impl TupleRetirementPublication for Command {
    fn published_through(&self) -> VersionResult<Option<CommitSequence>> {
        self.state.lock().prefix()
    }

    fn prepare(
        &self,
        retirement: &PreparedTupleRetirement,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        if retirement.database() != self.store.identity {
            return Err(VersionError::WrongDatabase);
        }
        let mut state = self.state.lock();
        state.prefix()?;
        match self
            .store
            .publish_autonomous(retirement.commit(), Durability::TupleCommand, control)
        {
            Ok(sequence) => {
                if let State::Open(Some((last, _))) = &mut *state {
                    *last = sequence;
                } else {
                    *state = State::Open(Some((sequence, control.for_durable_completion())));
                }
                Ok(())
            }
            Err(error @ VersionError::AutonomousCommitIndeterminate(_)) => {
                let error = Arc::new(error);
                *state = State::Indeterminate(Arc::clone(&error), control.for_durable_completion());
                Err(VersionError::TupleRetirementFailed(error))
            }
            Err(error) => Err(error),
        }
    }

    fn release_workspace(&self, _previous: Option<CommitSequence>) -> VersionResult<bool> {
        // The WAL owns all published entries. The command retains only a sequence and its completion control.
        self.state.lock().prefix().map(|_| false)
    }

    fn finish(&self) -> VersionResult<()> {
        let mut state = self.state.lock();
        match &*state {
            State::Open(Some((through, control))) => {
                self.store.synchronize_through(Some(*through), control)?;
            }
            State::Indeterminate(error, control) => {
                self.store.synchronize_through(None, control)?;
                return Err(VersionError::TupleRetirementFailed(Arc::clone(error)));
            }
            State::Open(None) | State::Finished => {}
        }
        *state = State::Finished;
        Ok(())
    }
}

impl Drop for Command {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}
