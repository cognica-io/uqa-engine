//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The address of one physical row version within a relation.

use std::num::NonZeroU16;

/// The packed block number followed by the item offset, without the alignment padding of a Rust struct.
pub type TupleIdentifierBytes = [u8; std::mem::size_of::<u32>() + std::mem::size_of::<u16>()];

/// The block and item offset of a SQL tuple identifier. Every bit pattern is a valid SQL value.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct TupleIdentifier {
    pub block: u32,
    pub offset: u16,
}

impl TupleIdentifier {
    /// The item pointer of a heap tuple that has not been stored in a relation.
    pub const INVALID: Self = Self {
        block: u32::MAX,
        offset: 0,
    };

    /// The storage image places the block before the offset, both in little-endian order.
    #[must_use]
    pub const fn to_le_bytes(self) -> TupleIdentifierBytes {
        let block = self.block.to_le_bytes();
        let offset = self.offset.to_le_bytes();
        [block[0], block[1], block[2], block[3], offset[0], offset[1]]
    }

    #[must_use]
    pub const fn from_le_bytes(bytes: TupleIdentifierBytes) -> Self {
        Self {
            block: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            offset: u16::from_le_bytes([bytes[4], bytes[5]]),
        }
    }

    /// The `PostgreSQL` binary result uses network byte order for both components.
    #[must_use]
    pub const fn to_be_bytes(self) -> TupleIdentifierBytes {
        let block = self.block.to_be_bytes();
        let offset = self.offset.to_be_bytes();
        [block[0], block[1], block[2], block[3], offset[0], offset[1]]
    }

    #[must_use]
    pub const fn from_be_bytes(bytes: TupleIdentifierBytes) -> Self {
        Self {
            block: u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            offset: u16::from_be_bytes([bytes[4], bytes[5]]),
        }
    }
}

impl std::fmt::Display for TupleIdentifier {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "({},{})", self.block, self.offset)
    }
}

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
    /// The least address in a physical relation.
    pub const FIRST: Self = Self {
        block: 0,
        offset: NonZeroU16::MIN,
    };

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
    pub const fn identifier(self) -> TupleIdentifier {
        TupleIdentifier {
            block: self.block,
            offset: self.offset.get(),
        }
    }

    #[must_use]
    pub const fn to_le_bytes(self) -> TupleIdentifierBytes {
        self.identifier().to_le_bytes()
    }

    #[must_use]
    pub fn from_le_bytes(bytes: TupleIdentifierBytes) -> Option<Self> {
        let value = TupleIdentifier::from_le_bytes(bytes);
        Self::new(value.block, value.offset)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuple_identifier_images_order_and_physical_domain() {
        let first = TupleIdentifier {
            block: 0x1234_5678,
            offset: 0x1234,
        };
        let stored = TupleLocation::new(first.block, first.offset).unwrap();
        assert_eq!(stored.identifier(), first);
        assert_eq!(stored.to_le_bytes(), [0x78, 0x56, 0x34, 0x12, 0x34, 0x12]);
        assert_eq!(first.to_be_bytes(), [0x12, 0x34, 0x56, 0x78, 0x12, 0x34]);
        assert_eq!(TupleIdentifier::from_be_bytes(first.to_be_bytes()), first);
        assert_eq!(
            TupleLocation::from_le_bytes(first.to_le_bytes()),
            Some(stored)
        );
        let ids = [
            TupleIdentifier {
                block: 0,
                offset: 0,
            },
            TupleIdentifier {
                block: 0,
                offset: u16::MAX,
            },
            TupleIdentifier {
                block: 1,
                offset: 0,
            },
            TupleIdentifier {
                block: u32::MAX,
                offset: u16::MAX,
            },
        ];
        assert!(ids
            .windows(2)
            .all(|pair| pair[0] < pair[1] && pair[0].to_be_bytes() < pair[1].to_be_bytes()));
        for id in ids {
            assert_eq!(TupleIdentifier::from_le_bytes(id.to_le_bytes()), id);
            assert_eq!(TupleLocation::from_le_bytes(id.to_le_bytes()), None);
        }
        assert_eq!(ids[3].to_string(), "(4294967295,65535)");
    }
}
