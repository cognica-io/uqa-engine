//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native tuple marks retain their own table generation, including while its definition or its replacement row is still private to a writer.

use super::{
    decode_record, invalid, NativeColumnType::Blob, NativeRecordFamily as Family,
    NativeRecordIdentity, NativeRecordLayout, NativeRecordOwner,
};
use rusqlite::types::ValueRef;
use uqa_core::{memory::BudgetedVec, TupleLocation};
use uqa_storage::{
    document_store::identifiers::DocumentIdNamespace,
    mvcc::{
        TupleDirectoryRecordLayout, TupleMarkRecordLayout, TupleVersionMark, TupleVersionRecord,
        VersionResult,
    },
    read_control::StorageReadControl,
};

pub(super) const SQL: &str = "CREATE TABLE _uqa_mvcc_native_tuple_marks (object_id BLOB NOT NULL, storage_generation BLOB NOT NULL, tuple_location BLOB NOT NULL, mark BLOB NOT NULL, PRIMARY KEY (object_id, storage_generation, tuple_location)) WITHOUT ROWID";
pub(super) const LAYOUT: NativeRecordLayout = NativeRecordLayout {
    family: Family::TupleMarks,
    table: "_uqa_mvcc_native_tuple_marks",
    columns: &["object_id", "storage_generation", "tuple_location", "mark"],
    column_types: &[Blob; 4],
    nullable: &[false; 4],
    primary_key: &[0, 1, 2],
    identity_columns: &[2],
    object_owned: true,
};

pub(in crate::mvcc) struct NativeTupleMarkRecords;

impl NativeTupleMarkRecords {
    fn owner(table: DocumentIdNamespace) -> VersionResult<NativeRecordIdentity> {
        NativeRecordIdentity::new(
            Family::TupleMarks,
            NativeRecordOwner::Object {
                identity: table.object,
                generation: table.generation,
            },
        )
    }
}

impl TupleDirectoryRecordLayout for NativeTupleMarkRecords {
    fn prefix(
        &self,
        table: DocumentIdNamespace,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        Self::owner(table)?.encode_prefix(&[], control)
    }

    fn decode_entry(
        &self,
        key: &[u8],
        value: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<(TupleLocation, TupleVersionRecord)> {
        let (identity, columns) = decode_record(key, value, control)?;
        if identity.family() != Family::TupleMarks {
            return Err(invalid("expected a native tuple mark"));
        }
        decode_values(&columns)
    }
}

impl TupleMarkRecordLayout for NativeTupleMarkRecords {
    fn directory(&self) -> Option<&dyn TupleDirectoryRecordLayout> {
        Some(self)
    }

    fn key(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        Self::owner(table)?.encode_key(&[ValueRef::Blob(&location.to_le_bytes())], control)
    }

    fn encode(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        mark: TupleVersionMark,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        self.encode_record(table, location, mark.into(), control)
    }

    fn encode_record(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        record: TupleVersionRecord,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        let mark = record.encode(control)?;
        LAYOUT.encode_values(
            &[
                ValueRef::Blob(&table.object),
                ValueRef::Blob(&table.generation),
                ValueRef::Blob(&location.to_le_bytes()),
                ValueRef::Blob(&mark),
            ],
            control,
        )
    }

    fn decode(
        &self,
        key: &[u8],
        value: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<TupleVersionMark> {
        self.decode_record(key, value, control)?.try_into()
    }

    fn decode_record(
        &self,
        key: &[u8],
        value: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<TupleVersionRecord> {
        self.decode_entry(key, value, control)
            .map(|(_, record)| record)
    }
}

pub(super) fn decode_values(
    values: &[ValueRef<'_>],
) -> VersionResult<(TupleLocation, TupleVersionRecord)> {
    let [_, _, ValueRef::Blob(location), ValueRef::Blob(mark)] = values else {
        return Err(invalid("invalid native tuple mark columns"));
    };
    let location = (*location)
        .try_into()
        .ok()
        .and_then(TupleLocation::from_le_bytes)
        .ok_or_else(|| invalid("invalid native tuple mark location"))?;
    Ok((location, TupleVersionRecord::decode(mark)?))
}
