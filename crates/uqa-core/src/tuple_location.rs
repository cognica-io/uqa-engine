//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The address of one physical row version within a relation.

use std::num::NonZeroU16;

/// A zero-based block and a one-based item offset. The all-ones block number is reserved.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(try_from = "(u32, u16)", into = "(u32, u16)")]
pub struct TupleLocation {
    block: u32,
    offset: NonZeroU16,
}

impl TupleLocation {
    /// Offsets fit the positive range of the SQL smallint used for tuple locks.
    pub const MAX_OFFSET: u16 = i16::MAX as u16;

    #[must_use]
    pub fn new(block: u32, offset: u16) -> Option<Self> {
        if block == u32::MAX || offset > Self::MAX_OFFSET {
            return None;
        }
        Some(Self {
            block,
            offset: NonZeroU16::new(offset)?,
        })
    }

    #[must_use]
    pub const fn block(self) -> u32 {
        self.block
    }

    #[must_use]
    pub const fn offset(self) -> u16 {
        self.offset.get()
    }

    #[must_use]
    pub const fn to_le_bytes(self) -> [u8; 6] {
        let block = self.block.to_le_bytes();
        let offset = self.offset.get().to_le_bytes();
        [block[0], block[1], block[2], block[3], offset[0], offset[1]]
    }

    #[must_use]
    pub fn from_le_bytes(bytes: [u8; 6]) -> Option<Self> {
        Self::new(
            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            u16::from_le_bytes([bytes[4], bytes[5]]),
        )
    }
}

impl TryFrom<(u32, u16)> for TupleLocation {
    type Error = &'static str;

    fn try_from((block, offset): (u32, u16)) -> Result<Self, Self::Error> {
        Self::new(block, offset).ok_or("invalid tuple block or item offset")
    }
}

impl From<TupleLocation> for (u32, u16) {
    fn from(location: TupleLocation) -> Self {
        (location.block(), location.offset())
    }
}
