//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    BTreeSet, BackendTransactionMode, ConstraintModeState, Engine, EngineDataSnapshot,
    FixedTransactionSnapshot, NontransactionalSequenceValues, SQLError, SQLParam, SQLResult,
    SessionStateSnapshot, StorageBackendError, StorageBackendResult, StorageSavepointId,
    TransactionCharacteristicsState, TransactionDirtyState, TransactionFrame, TransactionFrameKind,
    TransactionIntent, TransactionRowChange, TransactionSavepoint, TransactionStatus,
};

mod backend;
mod characteristics;
mod close;
pub(crate) use close::SessionClosure;
mod completion;
pub(crate) use completion::CompletionCounters;
pub use completion::{ExecutionCompletion, ExecutionOutcome};
mod control;
mod coordinator;
mod cumulative;
mod error;
pub(crate) use error::TransactionError;
mod failure;
mod fixed_identities;
use failure::{failed_transaction_error, panic_description};
mod frame_finish;
mod implicit;
pub(crate) mod prepared;
mod publication;
mod rollback;
pub(super) use rollback::RollbackCatalog;
use rollback::RollbackWork;
mod savepoints;
mod scope;
mod two_phase;
use scope::TransactionScope;
mod snapshots;
pub(super) use snapshots::FrameDataSnapshot;

mod constraints;
pub(crate) use constraints::DeferredReferencedKey;
mod row_locks_session;

#[cfg(test)]
mod tests;

mod command_scope;
pub(crate) use command_scope::run_mutation_command;

mod lock_execution;
