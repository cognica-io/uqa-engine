//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bounded receipt admission and explicit resolution ownership share short durable writes.

use redb::{ReadableDatabase, ReadableTable};
use uqa_storage::{
    mvcc::{
        receipt_lease_id, ReceiptAcknowledgement, ReceiptReclamation, ReceiptReclamationBatch,
        RetainedTransactionAllocation, SerializableCoordinator, SerializableGraph,
        SerializableLeases, StorageTransactionId, VersionError, VersionResult,
    },
    read_control::StorageReadControl,
};

use super::{codec, RedbRecordStore, METADATA, TRANSACTIONS};
use crate::error::redb_error;

impl RedbRecordStore {
    /// Set the database-wide maximum retained receipt count. Pending, unacknowledged and SSI-referenced receipts all count. Lowering the positive limit preserves existing entries and prevents allocation until reclamation makes room. The default is 65,536 entries.
    pub fn set_receipt_retention_limit(
        &self,
        limit: u64,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        control.cancellation().check()?;
        if limit == 0 {
            return Err(VersionError::InvalidEncoding(
                "invalid receipt retention limit",
            ));
        }
        let transaction = self.writer()?;
        {
            let mut metadata = transaction.open_table(METADATA).map_err(redb_error)?;
            codec::validate_metadata(&metadata, self.history.identity)?;
            metadata
                .insert("receipt_limit", limit.to_be_bytes().as_slice())
                .map_err(redb_error)?;
        }
        control.cancellation().check()?;
        transaction.commit().map_err(redb_error)?;
        Ok(())
    }
}

pub(super) fn allocate(
    store: &RedbRecordStore,
    managed: bool,
    control: &StorageReadControl,
    retain: impl FnOnce(StorageTransactionId) -> VersionResult<()>,
) -> VersionResult<StorageTransactionId> {
    control.cancellation().check()?;
    let transaction = store.writer()?;
    let id = stage_allocation(store.history.identity, &transaction, managed, retain)?;
    control.cancellation().check()?;
    transaction.commit().map_err(redb_error)?;
    Ok(id)
}

pub(super) fn stage_allocation(
    identity: super::DatabaseId,
    transaction: &redb::WriteTransaction,
    managed: bool,
    retain: impl FnOnce(StorageTransactionId) -> VersionResult<()>,
) -> VersionResult<StorageTransactionId> {
    let mut metadata = transaction.open_table(METADATA).map_err(redb_error)?;
    codec::validate_metadata(&metadata, identity)?;
    let allocation = codec::read_u64(&metadata, "allocated")?
        .checked_add(1)
        .ok_or(VersionError::TransactionIdsExhausted)?;
    let mut receipts = transaction.open_table(TRANSACTIONS).map_err(redb_error)?;
    available_slots(&metadata, &receipts)?;
    let id = StorageTransactionId::new(identity, allocation)?;
    retain(id)?;
    receipts
        .insert(
            allocation,
            [if managed { codec::MANAGED_RECEIPT } else { 0 }].as_slice(),
        )
        .map_err(redb_error)?;
    metadata
        .insert("allocated", allocation.to_be_bytes().as_slice())
        .map_err(redb_error)?;
    Ok(id)
}

pub(super) fn available_slots(
    metadata: &impl redb::ReadableTable<&'static str, &'static [u8]>,
    receipts: &impl redb::ReadableTableMetadata,
) -> VersionResult<u64> {
    let limit = codec::receipt_limit(metadata)?;
    let available = limit.saturating_sub(receipts.len().map_err(redb_error)?);
    if available == 0 {
        return Err(VersionError::ReceiptRetentionExhausted { limit });
    }
    Ok(available)
}

pub(super) fn allocate_managed(
    store: &RedbRecordStore,
    control: &StorageReadControl,
) -> VersionResult<RetainedTransactionAllocation> {
    store
        .receipts
        .with_admission(&store.history.database, control, |leases| {
            let mut owner = None;
            let id = allocate(store, true, control, |id| {
                owner = Some(leases.retain(receipt_lease_id(id), control)?);
                Ok(())
            })?;
            RetainedTransactionAllocation::retain(
                id,
                owner.expect("lease precedes managed allocation"),
            )
        })
}

pub(super) fn acknowledge(
    store: &RedbRecordStore,
    owner: Option<&RetainedTransactionAllocation>,
    acknowledgement: ReceiptAcknowledgement,
    control: &StorageReadControl,
) -> VersionResult<()> {
    if let Some(owner) = owner {
        owner.validate_acknowledgement(acknowledgement)?;
    }
    control.cancellation().check()?;
    let id = acknowledgement.transaction();
    store.check_identity(id)?;
    if owner.is_some_and(RetainedTransactionAllocation::has_resolution_lease) {
        let read = store.history.database.begin_read().map_err(redb_error)?;
        let managed = validate_acknowledgement(
            &read.open_table(METADATA).map_err(redb_error)?,
            &read.open_table(TRANSACTIONS).map_err(redb_error)?,
            acknowledgement,
        )?;
        if managed {
            // The lease protects this exact outcome until its last owner releases it for reclamation.
            control.cancellation().check()?;
            return Ok(());
        }
    }
    let transaction = store.writer()?;
    {
        let metadata = transaction.open_table(METADATA).map_err(redb_error)?;
        let mut receipts = transaction.open_table(TRANSACTIONS).map_err(redb_error)?;
        validate_acknowledgement(&metadata, &receipts, acknowledgement)?;
        if !acknowledge_row(&mut receipts, id.allocation())? {
            return Ok(());
        }
    }
    control.cancellation().check()?;
    transaction.commit().map_err(redb_error)?;
    Ok(())
}

/// Read the durable ownership flag and validate the complete outcome at one physical snapshot.
fn validate_acknowledgement(
    metadata: &impl ReadableTable<&'static str, &'static [u8]>,
    receipts: &impl ReadableTable<u64, &'static [u8]>,
    acknowledgement: ReceiptAcknowledgement,
) -> VersionResult<bool> {
    let id = acknowledgement.transaction();
    codec::validate_metadata(metadata, id.database())?;
    if id.allocation() > codec::read_u64(metadata, "allocated")? {
        return Err(VersionError::UnknownTransaction);
    }
    let (status, managed) = codec::status_and_owner(receipts, id)?;
    acknowledgement.validate(status)?;
    Ok(managed)
}

/// Mark terminal state without changing its receipt bytes or managed ownership. Recovery alone may change a pending abandoned owner to acknowledged-aborted.
fn acknowledge_row(
    table: &mut redb::Table<'_, u64, &'static [u8]>,
    allocation: u64,
) -> VersionResult<bool> {
    let mut encoded = [0; 41];
    let length = {
        let Some(value) = table.get(allocation).map_err(redb_error)? else {
            return Ok(false);
        };
        let bytes = value.value();
        let tag = codec::receipt_tag(bytes)?;
        let state = tag & !codec::MANAGED_RECEIPT;
        if matches!(state, 3 | 4) {
            return Ok(false);
        }
        encoded[..bytes.len()].copy_from_slice(bytes);
        encoded[0] = (tag & codec::MANAGED_RECEIPT) | if state == 2 { 4 } else { 3 };
        bytes.len()
    };
    table
        .insert(allocation, &encoded[..length])
        .map_err(redb_error)?;
    Ok(true)
}

pub(super) fn reclaim(store: &RedbRecordStore, control: &StorageReadControl) -> VersionResult<u64> {
    // Persist common participant recovery first. The subsequent admission loads an unchanged durable graph, so no receipt can disappear before its final publication reference is durably released.
    store.recover_serializable_participants(control)?;
    let mut removed = 0;
    store.with_serializable_admission(control, &mut |graph, _| {
        removed = store
            .receipts
            .with_admission(&store.history.database, control, |leases| {
                let removed = reclaim_admitted(store, graph, leases, control)?;
                leases.reclaim();
                Ok(removed)
            })?;
        Ok(())
    })?;
    Ok(removed)
}

fn reclaim_admitted(
    store: &RedbRecordStore,
    graph: &SerializableGraph,
    leases: &dyn SerializableLeases,
    control: &StorageReadControl,
) -> VersionResult<u64> {
    let transaction = store.writer()?;
    let mut removed = 0;
    {
        let metadata = transaction.open_table(METADATA).map_err(redb_error)?;
        codec::validate_metadata(&metadata, store.history.identity)?;
        let allocated = codec::read_u64(&metadata, "allocated")?;
        let mut receipts = transaction.open_table(TRANSACTIONS).map_err(redb_error)?;
        let mut batch =
            ReceiptReclamationBatch::new(store.history.identity, allocated, graph, leases, control);
        batch.reserve_page()?;
        for entry in receipts.iter().map_err(redb_error)? {
            control.cancellation().check()?;
            let (allocation, bytes) = entry.map_err(redb_error)?;
            let id = batch.transaction(allocation.value())?;
            let tag = codec::receipt_tag(bytes.value())?;
            if !batch.visit(
                id,
                matches!(tag & !codec::MANAGED_RECEIPT, 3 | 4),
                || Ok(tag & codec::MANAGED_RECEIPT != 0),
                || codec::decode_status(id, bytes.value()),
            )? {
                break;
            }
        }
        for (allocation, action) in batch.entries() {
            control.cancellation().check()?;
            if action == ReceiptReclamation::Remove {
                receipts.remove(allocation).map_err(redb_error)?;
                removed += 1;
            } else {
                acknowledge_row(&mut receipts, allocation)?;
            }
        }
    }
    control.cancellation().check()?;
    transaction.commit().map_err(redb_error)?;
    Ok(removed)
}
