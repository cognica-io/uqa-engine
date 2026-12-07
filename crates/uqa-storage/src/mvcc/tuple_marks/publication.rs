//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A command prepares physical retirements privately. Reading a prepared header, taking a backup, opening a competing writer or finishing the command can publish its complete prefix.

use super::super::{
    CommitSequence, DatabaseId, PreparedRecordCommit, VersionError, VersionResult,
    VersionedPersistence,
};
use crate::read_control::StorageReadControl;
use std::sync::Arc;
use uqa_core::memory::BudgetedVec;

/// Only the versioned tuple-mark layout constructs these immutable single-key comparisons.
#[derive(Clone)]
pub struct PreparedTupleRetirement {
    pub(in crate::mvcc) database: DatabaseId,
    pub(in crate::mvcc) commit: Arc<PreparedRecordCommit>,
}

impl PreparedTupleRetirement {
    pub fn database(&self) -> DatabaseId {
        self.database
    }

    pub fn commit(&self) -> &PreparedRecordCommit {
        &self.commit
    }

    pub fn key(&self) -> &[u8] {
        self.commit
            .resident()
            .expect("a single tuple retirement is resident")[0]
            .key()
    }
}

/// Resident prepared records are charged to the statement that owns them.
pub type TupleRetirementEntries = BudgetedVec<PreparedTupleRetirement>;

/// A command owns preparation, while the provider serializes publication with other observers and writers. Completing a command permanently closes its admission.
pub trait TupleRetirementPublication: Send + Sync {
    /// Admit a header operation and identify the last prefix this command has published.
    fn published_through(&self) -> VersionResult<Option<CommitSequence>>;
    fn prepare(
        &self,
        retirement: &PreparedTupleRetirement,
        control: &StorageReadControl,
    ) -> VersionResult<()>;
    /// Release this command's working memory by publishing its prefix. A concurrent reader can already have published it since admission.
    fn release_workspace(&self, previous: Option<CommitSequence>) -> VersionResult<bool>;
    fn finish(&self) -> VersionResult<()>;
}

/// Preparation authority for the physical provider that opened this command. Two independently opened copies of a database can have identical persisted identities.
pub struct TupleRetirementCommand {
    pub(in crate::mvcc) persistence: Arc<dyn VersionedPersistence>,
    pub(in crate::mvcc) publication: Arc<dyn TupleRetirementPublication>,
}

impl TupleRetirementCommand {
    pub(in crate::mvcc) fn prepare_header(
        &self,
        persistence: &Arc<dyn VersionedPersistence>,
        prepare: impl Fn() -> crate::StorageBackendResult<bool>,
    ) -> crate::StorageBackendResult<bool> {
        if !Arc::ptr_eq(&self.persistence, persistence) {
            return Err(VersionError::WrongDatabase.into_storage_error());
        }
        let previous = self
            .publication
            .published_through()
            .map_err(VersionError::into_storage_error)?;
        match prepare() {
            Err(crate::StorageBackendError::Memory(uqa_core::memory::MemoryError::Limit {
                ..
            })) if self
                .publication
                .release_workspace(previous)
                .map_err(VersionError::into_storage_error)? =>
            {
                prepare()
            }
            result => result,
        }
    }

    pub fn finish(&self) -> VersionResult<()> {
        self.publication.finish()
    }
}
