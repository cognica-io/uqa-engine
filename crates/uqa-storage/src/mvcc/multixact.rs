//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Immutable membership of a `PostgreSQL` `MultiXact`. Different tuple versions and relations can share a group.

use std::num::{NonZeroU32, NonZeroU64};
use uqa_core::{
    memory::{BudgetedVec, MemoryError},
    ordering::sort_by_with_control,
};

use super::{IdentifierAllocation, IdentifierRequest, VersionError, VersionResult};
use crate::{read_control::StorageReadControl, StorageBackendResult};

mod memory;
pub use memory::{CapturedMultiXacts, MemoryMultiXactStore};

/// Lock-only members precede the two updating modes, as in `PostgreSQL`'s `MultiXactStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum MultiXactStatus {
    ForKeyShare,
    ForShare,
    ForNoKeyUpdate,
    ForUpdate,
    NoKeyUpdate,
    Update,
}

impl MultiXactStatus {
    pub(super) fn decode(byte: u8) -> VersionResult<Self> {
        match byte {
            n if n == Self::ForKeyShare as u8 => Ok(Self::ForKeyShare),
            n if n == Self::ForShare as u8 => Ok(Self::ForShare),
            n if n == Self::ForNoKeyUpdate as u8 => Ok(Self::ForNoKeyUpdate),
            n if n == Self::ForUpdate as u8 => Ok(Self::ForUpdate),
            n if n == Self::NoKeyUpdate as u8 => Ok(Self::NoKeyUpdate),
            n if n == Self::Update as u8 => Ok(Self::Update),
            _ => Err(VersionError::InvalidEncoding("unknown MultiXact status")),
        }
    }

    pub const fn is_update(self) -> bool {
        matches!(self, Self::NoKeyUpdate | Self::Update)
    }

    /// Mode reported by `pg_get_multixact_members`.
    pub const fn sql_name(self) -> &'static str {
        match self {
            Self::ForKeyShare => "keysh",
            Self::ForShare => "sh",
            Self::ForNoKeyUpdate => "fornokeyupd",
            Self::ForUpdate => "forupd",
            Self::NoKeyUpdate => "nokeyupd",
            Self::Update => "upd",
        }
    }

    pub const fn lock_mode(self) -> Self {
        match self {
            Self::NoKeyUpdate => Self::ForNoKeyUpdate,
            Self::Update => Self::ForUpdate,
            lock => lock,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MultiXactMember {
    pub xid: NonZeroU32,
    pub status: MultiXactStatus,
}

impl MultiXactMember {
    const WIDTH: usize = size_of::<u32>() + size_of::<u8>();

    fn decode(bytes: [u8; Self::WIDTH]) -> VersionResult<Self> {
        let (xid, status) = bytes
            .split_first_chunk::<{ size_of::<u32>() }>()
            .expect("fixed member width");
        Ok(Self {
            xid: NonZeroU32::new(u32::from_le_bytes(*xid))
                .ok_or(VersionError::InvalidEncoding("zero MultiXact member XID"))?,
            status: MultiXactStatus::decode(status[0])?,
        })
    }
}

/// A nonempty set in (XID, status) order. One transaction may hold distinct modes in a group, but there is at most one updating member.
#[derive(Debug)]
pub struct MultiXactMembers(BudgetedVec<MultiXactMember>);

impl MultiXactMembers {
    pub fn new(
        mut members: BudgetedVec<MultiXactMember>,
        control: &StorageReadControl,
    ) -> VersionResult<Self> {
        sort_by_with_control(&mut members, &mut || control.check(), |left, right, _| {
            Ok(left.cmp(right))
        })?;
        let mut check = MemberOrder::default();
        for &member in members.iter() {
            control.check()?;
            check.accept(member)?;
        }
        check.finish()?;
        Ok(Self(members))
    }

    pub fn members(&self) -> &[MultiXactMember] {
        &self.0
    }

    pub fn encode(&self, control: &StorageReadControl) -> VersionResult<BudgetedVec<u8>> {
        control.check()?;
        let mut bytes = BudgetedVec::new(control.memory());
        bytes.reserve(
            self.0
                .len()
                .checked_mul(MultiXactMember::WIDTH)
                .ok_or(MemoryError::SizeOverflow)?,
        )?;
        for member in self.members() {
            control.check()?;
            bytes.extend_from_slice(&member.xid.get().to_le_bytes())?;
            bytes.push(member.status as u8)?;
        }
        Ok(bytes)
    }

    /// Validate physical records without allocating member slots.
    pub fn validate(bytes: &[u8], control: &StorageReadControl) -> VersionResult<()> {
        Self::visit(bytes, control, |_| Ok(()))
    }

    pub fn decode(bytes: &[u8], control: &StorageReadControl) -> VersionResult<Self> {
        let mut members = BudgetedVec::new(control.memory());
        Self::visit(bytes, control, |member| Ok(members.push(member)?))?;
        Ok(Self(members))
    }

    fn visit(
        bytes: &[u8],
        control: &StorageReadControl,
        mut visit: impl FnMut(MultiXactMember) -> VersionResult<()>,
    ) -> VersionResult<()> {
        control.check()?;
        let (entries, tail) = bytes.as_chunks::<{ MultiXactMember::WIDTH }>();
        if !tail.is_empty() {
            return Err(VersionError::InvalidEncoding("truncated MultiXact member"));
        }
        let mut check = MemberOrder::default();
        for entry in entries {
            control.check()?;
            let member = MultiXactMember::decode(*entry)?;
            check.accept(member)?;
            visit(member)?;
        }
        check.finish()
    }
}

#[derive(Default)]
struct MemberOrder {
    previous: Option<MultiXactMember>,
    has_update: bool,
}

impl MemberOrder {
    fn accept(&mut self, member: MultiXactMember) -> VersionResult<()> {
        if self.previous.is_some_and(|previous| previous >= member) {
            return Err(VersionError::InvalidEncoding(
                "MultiXact members must be distinct and ordered",
            ));
        }
        if member.status.is_update() && self.has_update {
            return Err(VersionError::InvalidEncoding("multiple MultiXact updaters"));
        }
        self.has_update |= member.status.is_update();
        self.previous = Some(member);
        Ok(())
    }

    fn finish(self) -> VersionResult<()> {
        self.previous
            .map(|_| ())
            .ok_or(VersionError::InvalidEncoding("empty MultiXact"))
    }
}

/// Membership of a group or its position outside the retained ID range.
pub enum MultiXactLookup {
    Members(MultiXactMembers),
    BeforeRetention,
    NotCreated,
}

/// Database-wide immutable group definitions. Successful publication survives rollback of the requesting transaction.
pub trait MultiXactStore: Send + Sync {
    fn create_multi_xact(
        &self,
        members: &MultiXactMembers,
        control: &StorageReadControl,
    ) -> StorageBackendResult<NonZeroU32>;
    fn multi_xact_members(
        &self,
        id: NonZeroU32,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<MultiXactMembers>>;

    fn lookup_multi_xact(
        &self,
        id: NonZeroU32,
        control: &StorageReadControl,
    ) -> StorageBackendResult<MultiXactLookup> {
        if let Some(members) = self.multi_xact_members(id, control)? {
            return Ok(MultiXactLookup::Members(members));
        }
        // The directory retains all published groups from its first allocation.
        // PostgreSQL compares their 32-bit IDs using signed modular distance.
        let before_first = id
            .get()
            .wrapping_sub(FIRST_MULTI_XACT_ID.get())
            .cast_signed()
            < 0;
        Ok(if before_first {
            MultiXactLookup::BeforeRetention
        } else {
            MultiXactLookup::NotCreated
        })
    }
}

pub trait MultiXactRecordLayout: Send + Sync {
    fn key(&self, id: NonZeroU32, control: &StorageReadControl) -> VersionResult<BudgetedVec<u8>>;
    fn encode(
        &self,
        id: NonZeroU32,
        members: &MultiXactMembers,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>>;
    fn decode(
        &self,
        key: &[u8],
        value: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<MultiXactMembers>;
}

/// The autonomous allocation floor transferred with a database's `MultiXact` directory.
pub const MULTIXACT_IDENTIFIER_NAMESPACE: &[u8] = b"uqa:multixact";
const FIRST_MULTI_XACT_ID: NonZeroU32 = NonZeroU32::MIN;

pub(super) const RESERVE_ID: IdentifierRequest = IdentifierRequest::Reserve {
    minimum: FIRST_MULTI_XACT_ID.get() as u64,
    maximum: u32::MAX as u64,
    count: NonZeroU64::MIN,
};

pub(super) fn allocated_id(reservation: IdentifierAllocation) -> VersionResult<NonZeroU32> {
    u32::try_from(reservation.watermark())
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or(VersionError::IdentifiersExhausted)
}

#[cfg(test)]
mod tests;
