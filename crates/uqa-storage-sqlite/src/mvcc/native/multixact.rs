//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::num::NonZeroU32;

use super::{
    decode_record, invalid,
    NativeColumnType::{Blob, Integer},
    NativeRecordFamily as Family, NativeRecordIdentity, NativeRecordLayout, NativeRecordNamespace,
    NativeRecordOwner,
};
use rusqlite::types::ValueRef;
use uqa_core::memory::BudgetedVec;
use uqa_storage::{
    mvcc::{MultiXactMembers, MultiXactRecordLayout, VersionResult},
    read_control::StorageReadControl,
};

pub(super) const SQL: &str = "CREATE TABLE _uqa_mvcc_native_multixacts (multi_id INTEGER NOT NULL, members BLOB NOT NULL, PRIMARY KEY (multi_id)) WITHOUT ROWID";
pub(super) const LAYOUT: NativeRecordLayout = NativeRecordLayout {
    family: Family::MultiXacts,
    table: "_uqa_mvcc_native_multixacts",
    columns: &["multi_id", "members"],
    column_types: &[Integer, Blob],
    nullable: &[false; 2],
    primary_key: &[0],
    identity_columns: &[0],
    object_owned: false,
};

fn member_bytes<'a>(values: &[ValueRef<'a>]) -> VersionResult<&'a [u8]> {
    let [ValueRef::Integer(id), ValueRef::Blob(bytes)] = values else {
        return Err(invalid("invalid native MultiXact columns"));
    };
    if u32::try_from(*id).ok().and_then(NonZeroU32::new).is_none() {
        return Err(invalid("invalid native MultiXact ID"));
    }
    Ok(bytes)
}

pub(super) fn validate(values: &[ValueRef<'_>], control: &StorageReadControl) -> VersionResult<()> {
    MultiXactMembers::validate(member_bytes(values)?, control)
}

impl MultiXactRecordLayout for NativeRecordNamespace {
    fn key(&self, id: NonZeroU32, control: &StorageReadControl) -> VersionResult<BudgetedVec<u8>> {
        NativeRecordIdentity::new(Family::MultiXacts, NativeRecordOwner::Database(self.0))?
            .encode_key(&[ValueRef::Integer(i64::from(id.get()))], control)
    }

    fn encode(
        &self,
        id: NonZeroU32,
        members: &MultiXactMembers,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        let bytes = members.encode(control)?;
        LAYOUT.encode_values(
            &[
                ValueRef::Integer(i64::from(id.get())),
                ValueRef::Blob(&bytes),
            ],
            control,
        )
    }

    fn decode(
        &self,
        key: &[u8],
        value: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<MultiXactMembers> {
        let (identity, columns) = decode_record(key, value, control)?;
        if identity
            != NativeRecordIdentity::new(Family::MultiXacts, NativeRecordOwner::Database(self.0))?
        {
            return Err(invalid("unexpected native MultiXact owner or family"));
        }
        MultiXactMembers::decode(member_bytes(&columns)?, control)
    }
}
