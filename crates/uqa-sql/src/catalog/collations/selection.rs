//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::num::NonZeroU32;

/// A bound collation OID. OID 1 is below the user allocation range and does not identify an installed collation. Keeping the indeterminate selection there leaves the full user OID range and a niche for an absent selection. The wire format always uses the original OID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollationSelection(NonZeroU32);

impl CollationSelection {
    pub const INDETERMINATE: Self = Self(NonZeroU32::MIN);

    /// Decode an identity before binding it against the statement's catalog snapshot.
    #[must_use]
    pub fn from_oid(oid: u32) -> Option<Self> {
        if oid == 0 {
            return Some(Self::INDETERMINATE);
        }
        if oid < crate::catalog::oids::FIRST_NORMAL_OBJECT_ID {
            super::system_collation(i64::from(oid))?;
        }
        NonZeroU32::new(oid).map(Self)
    }

    #[must_use]
    pub fn oid(self) -> u32 {
        if self == Self::INDETERMINATE {
            0
        } else {
            self.0.get()
        }
    }

    /// Routine parameters keep their declared collation when the arguments disagree.
    #[must_use]
    pub fn determinate_oid(self) -> Option<u32> {
        (self != Self::INDETERMINATE).then(|| self.oid())
    }

    /// User-created providers resolve through the statement's transactional catalog.
    #[must_use]
    pub const fn requires_catalog(self) -> bool {
        self.0.get() >= crate::catalog::oids::FIRST_NORMAL_OBJECT_ID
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
        Self::from_oid(oid)
            .ok_or_else(|| serde::de::Error::custom(format!("invalid collation OID {oid}")))
    }
}

#[cfg(test)]
mod tests;
