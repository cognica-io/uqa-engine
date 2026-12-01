//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::num::NonZeroU16;

/// An installed collation selected for a call, including `PostgreSQL`'s indeterminate OID zero. The installed OIDs fit in sixteen bits. Encoding OID + 1 keeps an optional selection within the call binding's two-byte budget. The serialized identity is the `PostgreSQL` OID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollationSelection(NonZeroU16);

impl CollationSelection {
    pub const INDETERMINATE: Self = Self(NonZeroU16::MIN);

    /// A selection for an installed collation, or the indeterminate selection for zero.
    #[must_use]
    pub fn from_oid(oid: u32) -> Option<Self> {
        if oid == 0 {
            return Some(Self::INDETERMINATE);
        }
        super::system_collation(i64::from(oid))?;
        u16::try_from(oid)
            .ok()?
            .checked_add(1)
            .and_then(NonZeroU16::new)
            .map(Self)
    }

    #[must_use]
    pub fn oid(self) -> u32 {
        u32::from(self.0.get() - 1)
    }
}

impl serde::Serialize for CollationSelection {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u32(self.oid())
    }
}

impl<'de> serde::Deserialize<'de> for CollationSelection {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let oid = <u32 as serde::Deserialize>::deserialize(deserializer)?;
        Self::from_oid(oid).ok_or_else(|| {
            serde::de::Error::custom(format!("collation {oid} is not a built-in collation"))
        })
    }
}

#[cfg(test)]
mod tests;
