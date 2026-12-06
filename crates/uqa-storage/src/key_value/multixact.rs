//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::num::NonZeroU32;
use uqa_core::memory::BudgetedVec;

use crate::{
    mvcc::{MultiXactMembers, MultiXactRecordLayout, VersionResult},
    read_control::StorageReadControl,
};

pub struct KeyValueMultiXactRecords;

impl MultiXactRecordLayout for KeyValueMultiXactRecords {
    fn key(&self, id: NonZeroU32, control: &StorageReadControl) -> VersionResult<BudgetedVec<u8>> {
        control.check()?;
        let mut key = BudgetedVec::new(control.memory());
        key.extend_from_slice(b"\0uqa-multixact-v1\0")?;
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
