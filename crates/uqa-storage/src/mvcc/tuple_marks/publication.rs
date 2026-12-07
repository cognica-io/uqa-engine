//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A command prepares physical retirements privately. Reading a prepared header, taking a backup, opening a competing writer or finishing the command can publish its complete prefix.

use super::super::{
    DatabaseId, PreparedRecordCommit, VersionError, VersionResult, VersionedPersistence,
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
    fn prepare(
        &self,
        retirement: &PreparedTupleRetirement,
        control: &StorageReadControl,
    ) -> VersionResult<()>;
    fn finish(&self) -> VersionResult<()>;
}

/// Preparation authority for the physical provider that opened this command. Two independently opened copies of a database can have identical persisted identities.
pub struct TupleRetirementCommand {
    pub(in crate::mvcc) persistence: Arc<dyn VersionedPersistence>,
    pub(in crate::mvcc) publication: Arc<dyn TupleRetirementPublication>,
}

impl TupleRetirementCommand {
    pub(in crate::mvcc) fn admit(
        &self,
        persistence: &Arc<dyn VersionedPersistence>,
    ) -> VersionResult<()> {
        if !Arc::ptr_eq(&self.persistence, persistence) {
            return Err(VersionError::WrongDatabase);
        }
        Ok(())
    }

    pub fn finish(&self) -> VersionResult<()> {
        self.publication.finish()
    }
}
