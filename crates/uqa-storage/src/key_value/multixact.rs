//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::num::NonZeroU32;
use uqa_core::memory::BudgetedVec;

use crate::{
    mvcc::{MultiXactMembers, MultiXactRecordLayout, VersionError, VersionResult},
    read_control::StorageReadControl,
};

pub struct KeyValueMultiXactRecords;

impl KeyValueMultiXactRecords {
    pub const PREFIX: &[u8] = b"\0uqa-multixact-v1\0";

    pub fn id(key: &[u8]) -> VersionResult<NonZeroU32> {
        key.strip_prefix(Self::PREFIX)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_be_bytes)
            .and_then(NonZeroU32::new)
            .ok_or(VersionError::InvalidEncoding("invalid MultiXact key"))
    }
}

impl MultiXactRecordLayout for KeyValueMultiXactRecords {
    fn key(&self, id: NonZeroU32, control: &StorageReadControl) -> VersionResult<BudgetedVec<u8>> {
        control.check()?;
        let mut key = BudgetedVec::new(control.memory());
        key.extend_from_slice(Self::PREFIX)?;
        key.extend_from_slice(&id.get().to_be_bytes())?;
        Ok(key)
    }

    fn encode(
        &self,
        _id: NonZeroU32,
        members: &MultiXactMembers,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        members.encode(control)
    }

    fn decode(
        &self,
        _key: &[u8],
        value: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<MultiXactMembers> {
        MultiXactMembers::decode(value, control)
    }
}
