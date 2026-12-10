//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Tuple mark keys use the storage generation and physical address, independent of document and table names.

use crate::{
    document_store::identifiers::DocumentIdNamespace,
    mvcc::{
        TupleMarkRecordLayout, TupleVersionMark, TupleVersionRecord, VersionError, VersionResult,
    },
    read_control::StorageReadControl,
};
use uqa_core::{memory::BudgetedVec, TupleLocation};

pub struct KeyValueTupleMarkRecords;

impl KeyValueTupleMarkRecords {
    pub const PREFIX: &[u8] = b"\0uqa-tuple-marks-v1\0";

    fn table_prefix(
        table: DocumentIdNamespace,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        control.check()?;
        let mut key = BudgetedVec::new(control.memory());
        key.extend_from_slice(Self::PREFIX)?;
        key.extend_from_slice(&table.object)?;
        key.extend_from_slice(&table.generation)?;
        Ok(key)
    }

    /// A tuple mark can outlive the row transaction that allocated its address. Addresses sort in physical order within a generation, including after reopening the database.
    pub fn last_location(
        snapshot: &crate::mvcc::MergedRecordSnapshot,
        table: DocumentIdNamespace,
        control: &StorageReadControl,
    ) -> VersionResult<Option<TupleLocation>> {
        let prefix = Self::table_prefix(table, control)?;
        let mut location = None;
        snapshot.visit_last_key(&prefix, None, control, &mut |key, _| {
            location = Some(Self::address(key)?.1);
            Ok(false)
        })?;
        Ok(location)
    }

    pub fn address(key: &[u8]) -> VersionResult<(DocumentIdNamespace, TupleLocation)> {
        let invalid = VersionError::InvalidEncoding("invalid tuple mark key");
        let Some((object, rest)) = key
            .strip_prefix(Self::PREFIX)
            .and_then(<[_]>::split_first_chunk)
        else {
            return Err(invalid);
        };
        let Some((generation, location)) = rest.split_first_chunk() else {
            return Err(invalid);
        };
        let address = uqa_core::TupleIdentifier::from_be_bytes(
            location
                .try_into()
                .map_err(|_| VersionError::InvalidEncoding("invalid tuple mark address width"))?,
        );
        let location = TupleLocation::new(address.block, address.offset).ok_or(invalid)?;
        Ok((
            DocumentIdNamespace {
                object: *object,
                generation: *generation,
            },
            location,
        ))
    }
}

impl crate::mvcc::TupleDirectoryRecordLayout for KeyValueTupleMarkRecords {
    fn prefix(
        &self,
        table: DocumentIdNamespace,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        Self::table_prefix(table, control)
    }

    fn decode_entry(
        &self,
        key: &[u8],
        value: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<(TupleLocation, TupleVersionRecord)> {
        Ok((
            Self::address(key)?.1,
            self.decode_record(key, value, control)?,
        ))
    }
}

impl TupleMarkRecordLayout for KeyValueTupleMarkRecords {
    fn directory(&self) -> Option<&dyn crate::mvcc::TupleDirectoryRecordLayout> {
        Some(self)
    }

    fn key(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        let mut key = Self::table_prefix(table, control)?;
        key.extend_from_slice(&location.identifier().to_be_bytes())?;
        Ok(key)
    }

    fn encode(
        &self,
        _table: DocumentIdNamespace,
        _location: TupleLocation,
        mark: TupleVersionMark,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        mark.encode(control)
    }

    fn decode(
        &self,
        _key: &[u8],
        value: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<TupleVersionMark> {
        control.check()?;
        TupleVersionMark::decode(value)
    }

    fn encode_record(
        &self,
        _table: DocumentIdNamespace,
        _location: TupleLocation,
        record: TupleVersionRecord,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        record.encode(control)
    }

    fn decode_record(
        &self,
        _key: &[u8],
        value: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<TupleVersionRecord> {
        control.check()?;
        TupleVersionRecord::decode(value)
    }
}
