//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A native row has a database-owned key containing the complete portable
//! instance address. Its binary primary key preserves logical suffix order.

use super::{NativeRecordIdentity, NativeRecordOwner};
use crate::{SQLiteError, SQLiteStorageBackend};
use uqa_storage::{
    model_records::{
        read_context, require_transaction, AddressForm, Encoded, ModelLayout, ModelNamespace,
        ModelRead, ModelStore, ModelView, ModelWrite,
    },
    mvcc::{DatabaseId, VersionError},
    read_control::KeyValueWhileVisitor,
    StorageBackendResult,
};

use super::{
    decode_record, encode_row, invalid, NativeColumnType::Blob, NativeRecordFamily as Family,
    NativeRecordLayout,
};
use rusqlite::types::ValueRef;
use uqa_core::memory::BudgetedVec;
use uqa_storage::{
    model_records::{decode_counter, ModelRecordKey},
    mvcc::{RecordDeltaLayout, VersionResult},
    read_control::StorageReadControl,
};

pub(super) const SQL:&str="CREATE TABLE _uqa_mvcc_native_model_records (address BLOB NOT NULL, payload BLOB NOT NULL, PRIMARY KEY (address)) WITHOUT ROWID";

pub(super) const LAYOUT: NativeRecordLayout = NativeRecordLayout {
    family: Family::ModelRecords,
    table: "_uqa_mvcc_native_model_records",
    columns: &["address", "payload"],
    column_types: &[Blob, Blob],
    nullable: &[false; 2],
    primary_key: &[0],
    identity_columns: &[0],
    object_owned: false,
};

pub(super) fn payload<'a>(values: &[ValueRef<'a>]) -> VersionResult<(&'a [u8], &'a [u8])> {
    let [ValueRef::Blob(address), ValueRef::Blob(value)] = values else {
        return Err(invalid("invalid native model row"));
    };
    Ok((address, value))
}

pub(super) fn validate(values: &[ValueRef<'_>]) -> VersionResult<()> {
    let (address, value) = payload(values)?;
    ModelRecordKey::validate(address, value)
}

pub(in crate::mvcc) struct NativeModelCounters;

fn counter<'a>(
    key: &[u8],
    row: &'a [u8],
    control: &StorageReadControl,
) -> VersionResult<(&'a [u8], &'a [u8])> {
    let (identity, values) = decode_record(key, row, control)?;
    if identity.family() != Family::ModelRecords {
        return Err(invalid("invalid native model counter family"));
    }
    let (address, value) = payload(&values)?;
    ModelRecordKey::counter(address)?;
    Ok((address, value))
}

impl RecordDeltaLayout<i64> for NativeModelCounters {
    fn decode(&self, key: &[u8], value: &[u8], control: &StorageReadControl) -> VersionResult<i64> {
        let (_, payload) = counter(key, value, control)?;
        decode_counter(payload)
    }
    fn encode(
        &self,
        key: &[u8],
        template: &[u8],
        state: &i64,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        let (address, _) = counter(key, template, control)?;
        encode_payload(address, &state.to_be_bytes(), control)
    }
}

struct NativeModels(NativeRecordIdentity);
impl NativeModels {
    fn new(database: DatabaseId) -> VersionResult<Self> {
        NativeRecordIdentity::new(Family::ModelRecords, NativeRecordOwner::Database(database))
            .map(Self)
    }
}

impl ModelLayout for NativeModels {
    fn address<'a>(
        &self,
        bytes: &'a [u8],
        form: AddressForm,
        control: &StorageReadControl,
    ) -> VersionResult<Encoded<'a>> {
        match form {
            AddressForm::Key => self.0.encode_key(&[ValueRef::Blob(bytes)], control),
            AddressForm::Prefix => self.0.encode_blob_prefix(bytes, control),
        }
        .map(Encoded::Framed)
    }
    fn decode<'a>(
        &self,
        key: &'a [u8],
        row: &'a [u8],
        control: &StorageReadControl,
    ) -> VersionResult<(&'a [u8], &'a [u8])> {
        let (identity, values) = decode_record(key, row, control)?;
        if identity != self.0 {
            return Err(invalid("model row outside native namespace"));
        }
        payload(&values)
    }
    fn encode<'a>(
        &self,
        address: &[u8],
        value: &'a [u8],
        control: &StorageReadControl,
    ) -> VersionResult<Encoded<'a>> {
        encode_payload(address, value, control).map(Encoded::Framed)
    }
}

fn encode_payload(
    address: &[u8],
    value: &[u8],
    control: &StorageReadControl,
) -> VersionResult<BudgetedVec<u8>> {
    encode_row(&[ValueRef::Blob(address), ValueRef::Blob(value)], control)
}

impl ModelStore for SQLiteStorageBackend {
    fn visit(
        &self,
        read: ModelRead<'_>,
        control: &StorageReadControl,
        visit: &mut KeyValueWhileVisitor<'_>,
    ) -> StorageBackendResult<()> {
        let context = read_context(self)?;
        let snapshot = self
            .connection()
            .native_snapshot()?
            .ok_or(SQLiteError::SessionMappingMismatch)?;
        ModelView {
            layout: &NativeModels::new(snapshot.database)
                .map_err(VersionError::into_storage_error)?,
            reader: &snapshot.record_read(),
            control,
        }
        .visit(read, context.as_ref(), visit)
        .map_err(VersionError::into_storage_error)
    }
    fn apply(
        &self,
        namespace: ModelNamespace,
        write: ModelWrite<'_>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<()> {
        let staged = self
            .connection()
            .try_with_native_transaction_write(|snapshot, batch| {
                ModelView {
                    layout: &NativeModels::new(snapshot.database)?,
                    reader: &snapshot.record_read(),
                    control,
                }
                .apply(namespace, write, batch)?;
                Ok(())
            })?;
        require_transaction(staged.is_some())
    }
}
