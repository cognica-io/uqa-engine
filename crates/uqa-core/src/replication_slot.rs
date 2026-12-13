//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Shared wire and catalog constraints for replication slots.

use crate::catalog_identity::NAME_STORAGE_BYTES;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Default server capacity for physical and logical replication slots together.
pub const DEFAULT_MAX_REPLICATION_SLOTS: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotNameError {
    Empty,
    TooLong,
    Character,
}

/// A validated ASCII name kept inline so recovery cannot retain unbounded keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SlotName([u8; NAME_STORAGE_BYTES]);

impl SlotName {
    pub fn parse(name: &str) -> Result<Self, SlotNameError> {
        if name.is_empty() {
            return Err(SlotNameError::Empty);
        }
        if name.len() >= NAME_STORAGE_BYTES {
            return Err(SlotNameError::TooLong);
        }
        if !name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        {
            return Err(SlotNameError::Character);
        }
        let mut bytes = [0; NAME_STORAGE_BYTES];
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        Ok(Self(bytes))
    }

    pub fn as_str(&self) -> &str {
        let end = self
            .0
            .iter()
            .position(|&b| b == 0)
            .expect("terminated slot name");
        std::str::from_utf8(&self.0[..end]).expect("ASCII slot name")
    }
}

impl Serialize for SlotName {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SlotName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = std::borrow::Cow::<'de, str>::deserialize(deserializer)?;
        Self::parse(&name).map_err(|_| serde::de::Error::custom("invalid replication slot name"))
    }
}
