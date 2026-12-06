//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Tuple mark keys use the storage generation and physical address, independent of document and table names.

use crate::{
    document_store::identifiers::DocumentIdNamespace,
    mvcc::{TupleMarkRecordLayout, TupleVersionMark, VersionError, VersionResult},
    read_control::StorageReadControl,
};
use uqa_core::{memory::BudgetedVec, TupleLocation};

pub struct KeyValueTupleMarkRecords;

impl KeyValueTupleMarkRecords {
    pub const PREFIX: &[u8] = b"\0uqa-tuple-marks-v1\0";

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

impl TupleMarkRecordLayout for KeyValueTupleMarkRecords {
    fn key(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        control.check()?;
        let mut key = BudgetedVec::new(control.memory());
        key.extend_from_slice(Self::PREFIX)?;
        key.extend_from_slice(&table.object)?;
        key.extend_from_slice(&table.generation)?;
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
}
