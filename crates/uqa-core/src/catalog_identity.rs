//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A catalog object's durable incarnation and public address, independent of its display name.

/// Catalog name width including its terminating zero byte.
pub const NAME_STORAGE_BYTES: usize = 64;

/// The storage incarnation shared by durable transactions and installed types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DatabaseId([u8; 16]);

impl DatabaseId {
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
    pub const fn as_bytes(self) -> [u8; 16] {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogObjectIdentity {
    pub object_id: [u8; 16],
    pub oid: i64,
}

impl CatalogObjectIdentity {
    pub fn is_valid(self) -> bool {
        self.object_id != [0; 16] && u32::try_from(self.oid).is_ok_and(|oid| oid != 0)
    }
}

/// The local identifier shared by the origin catalog and transaction log.
/// Zero marks a local transaction and all ones marks a change that must
/// never be replicated. Neither sentinel can own an origin.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(try_from = "u16")]
pub struct ReplicationOriginNumber(std::num::NonZeroU16);

impl ReplicationOriginNumber {
    pub const MAX: u16 = u16::MAX - 1;

    pub const fn get(self) -> u16 {
        self.0.get()
    }

    pub fn oid(self) -> std::num::NonZeroU32 {
        self.0.into()
    }
}

impl TryFrom<u16> for ReplicationOriginNumber {
    type Error = &'static str;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        std::num::NonZeroU16::new(value)
            .filter(|id| id.get() <= Self::MAX)
            .map(Self)
            .ok_or("reserved replication origin identifier")
    }
}
