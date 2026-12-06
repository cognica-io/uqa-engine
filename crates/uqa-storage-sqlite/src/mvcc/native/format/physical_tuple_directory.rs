//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Move physical catalog headers into the native baseline under the same conversion admission as the source rows.

use super::{physical, Family};
use crate::{
    mvcc::{identifiers, Error, PhysicalResult},
    ManagedConnection,
};
use rusqlite::{types::ValueRef, Connection};
use uqa_storage::{
    document_store::identifiers::DocumentIdNamespace,
    key_value::{KeyValueMultiXactRecords, KeyValueTupleMarkRecords},
    mvcc::{IdentifierRequest, VersionError, MULTIXACT_IDENTIFIER_NAMESPACE},
    read_control::StorageReadControl,
    KeyValueStore,
};

fn observe_block(
    transaction: &Connection,
    table: DocumentIdNamespace,
    block: u32,
) -> PhysicalResult<()> {
    identifiers::apply_request(
        transaction,
        &table.tuple_block_namespace(),
        IdentifierRequest::Observe(u64::from(block)),
    )?;
    Ok(())
}

/// Transfer the serialized high-water mark even if the rows that advanced it have been deleted. This also covers the projected catalog heaps.
pub(super) fn import_allocation_record(
    transaction: &Connection,
    values: &[ValueRef<'_>],
) -> PhysicalResult<()> {
    let [ValueRef::Text(key), ValueRef::Text(value)] = values else {
        return Ok(());
    };
    if let Some((owner, location)) = DocumentIdNamespace::decode_serialized_tuple_end(key, value)
        .map_err(VersionError::Storage)?
    {
        observe_block(transaction, owner, location.block())?;
    }
    Ok(())
}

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
    let mut last_block = None;
    records
        .visit_prefix_after(
            KeyValueTupleMarkRecords::PREFIX,
            None,
            usize::MAX,
            control,
            &mut |key, value| {
                let (table, location) = KeyValueTupleMarkRecords::address(key)
                    .map_err(VersionError::into_storage_error)?;
                let block = (table, location.block());
                if last_block != Some(block) {
                    observe_block(transaction, table, location.block())
                        .map_err(Error::into_version)
                        .map_err(VersionError::into_storage_error)?;
                    last_block = Some(block);
                }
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
            IdentifierRequest::Observe(floor),
        )?;
    }
    ManagedConnection::forget_tuple_directory_owner(transaction)?;
    Ok(())
}
