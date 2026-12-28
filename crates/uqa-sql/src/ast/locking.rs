//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use serde::{Deserialize, Serialize};

/// Explicit table-lock modes; compatibility is owned by the execution lock manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TableLockMode {
    AccessShare,
    RowShare,
    RowExclusive,
    ShareUpdateExclusive,
    Share,
    ShareRowExclusive,
    Exclusive,
    AccessExclusive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockTableTarget {
    pub name: String,
    pub include_descendants: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockTableStmt {
    pub targets: Vec<LockTableTarget>,
    pub mode: TableLockMode,
    pub nowait: bool,
}

/// One `PostgreSQL` row-locking clause, including optional `OF` targets and the `NOWAIT` / `SKIP LOCKED` wait policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockingClause {
    pub strength: LockStrength,
    pub wait: LockWait,
    /// Relation names from `OF t [, ...]`. Empty means every lockable relation in the query block.
    pub relations: Vec<String>,
    /// The first invalid row mark is reported after binding this block's expressions.
    #[serde(skip)]
    pub problem: Option<RowLockProblem>,
}

/// A syntax-level row mark can be checked without a catalog. The location belongs
/// to this invocation only. Invalid marks never enter stored definitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowLockProblem {
    pub(crate) cause: RowLockCause,
    pub(crate) position: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowLockCause {
    Missing(usize),
    Qualified,
    NotAllowedWith(&'static str),
    NotAppliedTo(&'static str),
    Values,
}

/// `PostgreSQL` row-lock strength, strongest last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum LockStrength {
    ForKeyShare,
    ForShare,
    ForNoKeyUpdate,
    ForUpdate,
}

impl LockStrength {
    /// SQL keyword phrase used in `PostgreSQL` error messages.
    #[must_use]
    pub const fn sql_name(self) -> &'static str {
        match self {
            Self::ForKeyShare => "FOR KEY SHARE",
            Self::ForShare => "FOR SHARE",
            Self::ForNoKeyUpdate => "FOR NO KEY UPDATE",
            Self::ForUpdate => "FOR UPDATE",
        }
    }
}

/// Wait policy for a row-locking clause, ordered from blocking to immediate failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum LockWait {
    Block,
    SkipLocked,
    NoWait,
}
