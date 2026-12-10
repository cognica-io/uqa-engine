//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use rusqlite::{params, types::ValueRef, Connection, Row};
use uqa_storage::mvcc::{
    CommitReceipt, CommitSequence, CommitStatus, DatabaseId, StorageTransactionId, VersionError,
};

use super::PhysicalResult;

pub(super) struct Header {
    pub(super) allocated: u64,
    pub(super) receipt_limit: u64,
    pub(super) sequence: CommitSequence,
    pub(super) sequence_durable: CommitSequence,
    pub(super) catalog_sequence: CommitSequence,
    pub(super) key_value_mapping: bool,
}

pub(super) fn bytes<'a>(row: &'a Row<'_>, column: usize) -> PhysicalResult<&'a [u8]> {
    match row.get_ref(column)? {
        ValueRef::Blob(bytes) => Ok(bytes),
        _ => Err(VersionError::InvalidEncoding("expected a record BLOB").into()),
    }
}

pub(super) fn integer(bytes: &[u8]) -> PhysicalResult<u64> {
    Ok(u64::from_be_bytes(bytes.try_into().map_err(|_| {
        VersionError::InvalidEncoding("invalid sequence length")
    })?))
}

pub(super) fn header(connection: &Connection, expected: DatabaseId) -> PhysicalResult<Header> {
    let (identity, header, pending) = restoration_header(connection)?;
    if identity != expected {
        return Err(VersionError::WrongDatabase.into());
    }
    if pending.is_some() {
        return Err(crate::SQLiteError::DatabaseRestoreIncomplete.into());
    }
    Ok(header)
}

/// Inspect a durable restore intent before normal record access is allowed. The restore owner must validate its external source/target request and physical schema separately.
pub(super) fn restoration_header(
    connection: &Connection,
) -> PhysicalResult<(DatabaseId, Header, Option<DatabaseId>)> {
    // Decode the marker before touching fields absent from predecessor schemas, preserving their typed format rejection.
    let mut statement =
        connection.prepare_cached("SELECT * FROM _uqa_mvcc_metadata WHERE singleton = 1")?;
    let mut rows = statement.query([])?;
    let row = rows
        .next()?
        .ok_or(VersionError::InvalidEncoding("missing record metadata"))?;
    if row.get::<_, i64>(1)? != super::schema::RECORD_FORMAT {
        return Err(VersionError::InvalidEncoding("unknown record format").into());
    }
    let database = identity(bytes(row, 2)?)?;
    let pending = match row.get_ref(6)? {
        ValueRef::Null => None,
        _ => Some(identity(bytes(row, 6)?)?),
    };
    if pending == Some(database) {
        return Err(VersionError::InvalidRestoreIdentity.into());
    }
    let sequence = CommitSequence::from_u64(integer(bytes(row, 4)?)?);
    let catalog_sequence = match row.get_ref(9)? {
        ValueRef::Null => sequence,
        _ => CommitSequence::from_u64(integer(bytes(row, 9)?)?),
    };
    if catalog_sequence > sequence {
        return Err(
            VersionError::InvalidEncoding("catalog sequence exceeds record sequence").into(),
        );
    }
    let sequence_durable = CommitSequence::from_u64(integer(bytes(row, 8)?)?);
    if sequence_durable > sequence {
        return Err(
            VersionError::InvalidEncoding("sequence durability exceeds publication").into(),
        );
    }
    Ok((
        database,
        Header {
            allocated: integer(bytes(row, 3)?)?,
            receipt_limit: u64::try_from(row.get::<_, i64>(7)?)
                .ok()
                .filter(|limit| *limit != 0)
                .ok_or(VersionError::InvalidEncoding(
                    "invalid receipt retention limit",
                ))?,
            sequence,
            sequence_durable,
            catalog_sequence,
            key_value_mapping: match row.get::<_, i64>(5)? {
                0 => false,
                1 => true,
                _ => return Err(VersionError::InvalidEncoding("unknown record mapping").into()),
            },
        },
        pending,
    ))
}

pub(super) fn identity(bytes: &[u8]) -> PhysicalResult<DatabaseId> {
    Ok(DatabaseId::from_bytes(bytes.try_into().map_err(|_| {
        VersionError::InvalidEncoding("invalid database identity")
    })?))
}

pub(super) fn status(
    connection: &Connection,
    transaction: StorageTransactionId,
) -> PhysicalResult<CommitStatus> {
    let mut statement = connection.prepare_cached(
        "SELECT status, sequence, fingerprint FROM _uqa_mvcc_transactions WHERE allocation = ?1",
    )?;
    let id = transaction.allocation().to_be_bytes();
    let mut rows = statement.query(params![id.as_slice()])?;
    let Some(row) = rows.next()? else {
        return Ok(CommitStatus::Unknown);
    };
    receipt_status(row, transaction)
}

pub(super) fn receipt_status(
    row: &Row<'_>,
    transaction: StorageTransactionId,
) -> PhysicalResult<CommitStatus> {
    let status: i64 = row.get(0)?;
    match status {
        0 | 1 | 3
            if matches!(row.get_ref(1)?, ValueRef::Null)
                && matches!(row.get_ref(2)?, ValueRef::Null) =>
        {
            Ok(if status == 0 {
                CommitStatus::Pending
            } else {
                CommitStatus::Aborted
            })
        }
        2 | 4 => Ok(CommitStatus::Committed(CommitReceipt {
            transaction,
            sequence: CommitSequence::from_u64(integer(bytes(row, 1)?)?),
            fingerprint: bytes(row, 2)?
                .try_into()
                .map_err(|_| VersionError::InvalidEncoding("invalid commit fingerprint"))?,
        })),
        _ => Err(VersionError::InvalidEncoding("invalid transaction receipt").into()),
    }
}

pub(super) fn head(connection: &Connection, key: &[u8]) -> PhysicalResult<Option<CommitSequence>> {
    if let Some((sequence, _)) = head_state(connection, key)? {
        return Ok(Some(sequence));
    }
    Ok(super::runs::info(connection, key)?.map(|(sequence, _)| sequence))
}

pub(super) fn head_state(
    connection: &Connection,
    key: &[u8],
) -> PhysicalResult<Option<(CommitSequence, bool)>> {
    let mut statement = connection
        .prepare_cached("SELECT sequence, compacted FROM _uqa_mvcc_heads WHERE key = ?1")?;
    let mut rows = statement.query(params![key])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    decode_head(row).map(Some)
}

pub(super) fn decode_head(row: &Row<'_>) -> PhysicalResult<(CommitSequence, bool)> {
    let sequence = integer(bytes(row, 0)?)?;
    let compacted: i64 = row.get(1)?;
    if sequence == 0 || !matches!(compacted, 0 | 1) {
        return Err(VersionError::InvalidEncoding("invalid record head").into());
    }
    Ok((CommitSequence::from_u64(sequence), compacted == 1))
}
