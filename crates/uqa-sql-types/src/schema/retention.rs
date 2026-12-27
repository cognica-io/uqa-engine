//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use uqa_core::memory::{Produced, ProductionControl};
use uqa_core::{memory::MemoryError, QueryCancelled, ValueRetentionError};
mod columns;
mod identities;
#[derive(Debug, thiserror::Error)]
pub enum CatalogRetentionError {
    #[error(transparent)]
    SQL(#[from] crate::SQLError),
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error(transparent)]
    Cancelled(#[from] QueryCancelled),
    #[error("validated column expression contains a subquery")]
    UnexpectedSubquery,
    #[error("malformed {kind} value: {reason}")]
    Malformed { kind: &'static str, reason: String },
}

impl From<ValueRetentionError> for CatalogRetentionError {
    fn from(error: ValueRetentionError) -> Self {
        match error {
            ValueRetentionError::Memory(error) => Self::Memory(error),
            ValueRetentionError::Cancelled(error) => Self::Cancelled(error),
            ValueRetentionError::Malformed { kind, reason } => Self::Malformed { kind, reason },
        }
    }
}

impl From<CatalogRetentionError> for crate::SQLError {
    fn from(error: CatalogRetentionError) -> Self {
        match error {
            CatalogRetentionError::SQL(error) => error,
            CatalogRetentionError::Memory(error) => error.into(),
            CatalogRetentionError::Cancelled(error) => Self::Cancelled(error),
            CatalogRetentionError::UnexpectedSubquery => Self::Internal(error.to_string()),
            CatalogRetentionError::Malformed { .. } => Self::Routine {
                sqlstate: "XX001".into(),
                message: error.to_string(),
            },
        }
    }
}

type Result<T> = std::result::Result<T, CatalogRetentionError>;
