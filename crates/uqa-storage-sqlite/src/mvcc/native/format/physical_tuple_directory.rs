//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Move physical catalog headers into the native baseline under the same conversion admission as the source rows.

use rusqlite::{types::ValueRef, Connection};
use uqa_storage::{
    key_value::{KeyValueMultiXactRecords, KeyValueTupleMarkRecords},
    mvcc::{VersionError, MULTIXACT_IDENTIFIER_NAMESPACE},
    read_control::StorageReadControl,
    KeyValueStore,
};

use super::{physical, Family};
use crate::{
    mvcc::{identifiers, Error, PhysicalResult},
    ManagedConnection,
};

pub(super) fn import(
    transaction: &Connection,
    source: Option<&ManagedConnection>,
    control: &StorageReadControl,
) -> PhysicalResult<()> {
    let Some(owner) = ManagedConnection::tuple_directory_owner(transaction)? else {
        return Ok(());
    };
    let source = source.ok_or(VersionError::InvalidEncoding(
        "physical tuple directory requires its database owner",
    ))?;
    let records =
        source.physical_tuple_directory(crate::mvcc::RecordBinding::Open(owner), control)?;
    records
        .visit_prefix_after(
            KeyValueTupleMarkRecords::PREFIX,
            None,
            usize::MAX,
            control,
            &mut |key, value| {
                let (table, location) = KeyValueTupleMarkRecords::address(key)
                    .map_err(VersionError::into_storage_error)?;
                physical::upsert(
                    transaction,
                    Family::TupleMarks.layout(),
                    &[
                        ValueRef::Blob(&table.object),
                        ValueRef::Blob(&table.generation),
                        ValueRef::Blob(&location.to_le_bytes()),
                        ValueRef::Blob(value),
                    ],
                    control,
                )
                .map_err(Error::into_version)
                .map_err(VersionError::into_storage_error)
            },
        )
        .map_err(VersionError::Storage)?;
    records
        .visit_prefix_after(
            KeyValueMultiXactRecords::PREFIX,
            None,
            usize::MAX,
            control,
            &mut |key, value| {
                let id =
                    KeyValueMultiXactRecords::id(key).map_err(VersionError::into_storage_error)?;
                physical::upsert(
                    transaction,
                    Family::MultiXacts.layout(),
                    &[
                        ValueRef::Integer(i64::from(id.get())),
                        ValueRef::Blob(value),
                    ],
                    control,
                )
                .map_err(Error::into_version)
                .map_err(VersionError::into_storage_error)
            },
        )
        .map_err(VersionError::Storage)?;
    if let Some(floor) = records
        .identifier_watermark(MULTIXACT_IDENTIFIER_NAMESPACE)
        .map_err(VersionError::Storage)?
    {
        identifiers::apply_request(
            transaction,
            MULTIXACT_IDENTIFIER_NAMESPACE,
            uqa_storage::mvcc::IdentifierRequest::Observe(floor),
        )?;
    }
    ManagedConnection::forget_tuple_directory_owner(transaction)?;
    Ok(())
}
