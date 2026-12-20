//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native document decoding reserves payloads before allocation and transfers their leases to readers.

use uqa_core::{
    json::JSONReadError,
    memory::{Budgeted, BudgetedVec},
    Value, ValueRetentionError,
};
use uqa_storage::read_control::StorageReadControl;

use super::{DocId, SQLiteError};

mod blob;
mod container;
mod identifiers;
pub(super) mod rows;
mod typed;

pub(super) use blob::{decode_blob, marker, Marker};

fn retention_error(error: ValueRetentionError) -> JSONReadError {
    match error {
        ValueRetentionError::Memory(error) => JSONReadError::Memory(error),
        ValueRetentionError::Cancelled(error) => JSONReadError::Cancelled(error),
        ValueRetentionError::Malformed { kind, reason } => {
            JSONReadError::Malformed { kind, reason }
        }
    }
}

pub(super) fn read_error(error: JSONReadError) -> SQLiteError {
    match error {
        JSONReadError::Memory(error) => SQLiteError::Memory(error),
        JSONReadError::Cancelled(error) => SQLiteError::Cancelled(error),
        JSONReadError::InvalidJson => {
            SQLiteError::StorageBackend("invalid persisted document value".into())
        }
        error @ JSONReadError::Malformed { .. } => {
            SQLiteError::StorageBackend(format!("invalid persisted document value: {error}"))
        }
    }
}

pub(super) fn corrupt(table: &str, doc_id: DocId, field: &str, reason: &str) -> SQLiteError {
    SQLiteError::CorruptDocumentBlob {
        table: table.to_owned(),
        doc_id,
        field: field.to_owned(),
        reason: reason.to_owned(),
    }
}

#[cfg(test)]
mod tests;
