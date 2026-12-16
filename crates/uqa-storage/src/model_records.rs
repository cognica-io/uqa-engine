//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A model receives only the suffix of each logical key. The host selects
//! the physical owner and layout from the pinned instance generation.

mod memory;
pub use memory::{CapturedModelRecords, MemoryModelRecords};
mod session;
pub use session::{
    read_context, require_transaction, AddressForm, Encoded, ModelChange, ModelEdit, ModelLayout,
    ModelRead, ModelStore, ModelView, ModelWrite,
};

use crate::{
    mvcc::{RecordDeltaLayout, VersionError, VersionResult},
    read_control::StorageReadControl,
};
use std::num::NonZeroU32;
use uqa_core::memory::BudgetedVec;

/// The database incarnation is provided by the bound storage session. A rename
/// keeps both identifiers, an upgrade replaces the storage generation, and a
/// newly created instance receives a new object identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModelNamespace {
    object: [u8; 16],
    generation: [u8; 16],
}

impl ModelNamespace {
    pub fn new(object: [u8; 16], generation: [u8; 16]) -> VersionResult<Self> {
        if object == [0; 16] || generation == [0; 16] {
            return Err(VersionError::InvalidEncoding("zero data model identity"));
        }
        Ok(Self { object, generation })
    }
    pub fn object(self) -> [u8; 16] {
        self.object
    }
    pub fn generation(self) -> [u8; 16] {
        self.generation
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ModelRecordKind {
    Data,
    Counter,
}

impl ModelRecordKind {
    pub const fn code(self) -> u8 {
        match self {
            Self::Data => 0,
            Self::Counter => 1,
        }
    }
    pub fn from_code(code: u8) -> VersionResult<Self> {
        [Self::Data, Self::Counter]
            .into_iter()
            .find(|kind| kind.code() == code)
            .ok_or(VersionError::InvalidEncoding("invalid model record kind"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModelSection {
    pub namespace: ModelNamespace,
    pub section: NonZeroU32,
    pub kind: ModelRecordKind,
}

pub struct ModelRecordKey;

impl ModelRecordKey {
    pub const PREFIX: &[u8] = b"\0uqa-data-model-v1\0";

    pub fn namespace_prefix(
        namespace: ModelNamespace,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        control.check()?;
        let mut encoded = BudgetedVec::new(control.memory());
        encoded.extend_from_slice(Self::PREFIX)?;
        encoded.extend_from_slice(&namespace.object)?;
        encoded.extend_from_slice(&namespace.generation)?;
        Ok(encoded)
    }

    pub fn key(
        section: ModelSection,
        suffix: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        let mut key = Self::namespace_prefix(section.namespace, control)?;
        key.extend_from_slice(&section.section.get().to_be_bytes())?;
        key.push(section.kind.code())?;
        key.extend_from_slice(suffix)?;
        Ok(key)
    }

    pub fn address(key: &[u8]) -> VersionResult<(ModelSection, &[u8])> {
        let invalid = || VersionError::InvalidEncoding("invalid model record key");
        let prefix = key.strip_prefix(Self::PREFIX).ok_or_else(invalid)?;
        let (object, rest) = prefix.split_first_chunk().ok_or_else(invalid)?;
        let (generation, rest) = rest.split_first_chunk().ok_or_else(invalid)?;
        let (section, rest) = rest.split_first_chunk().ok_or_else(invalid)?;
        let (tag, suffix) = rest.split_first().ok_or_else(invalid)?;
        let section = NonZeroU32::new(u32::from_be_bytes(*section)).ok_or_else(invalid)?;
        let namespace = ModelNamespace::new(*object, *generation)?;
        let kind = ModelRecordKind::from_code(*tag)?;
        Ok((
            ModelSection {
                namespace,
                section,
                kind,
            },
            suffix,
        ))
    }

    pub fn validate(key: &[u8], value: &[u8]) -> VersionResult<()> {
        if Self::address(key)?.0.kind == ModelRecordKind::Counter {
            decode_counter(value)?;
        }
        Ok(())
    }

    pub fn counter(key: &[u8]) -> VersionResult<()> {
        if Self::address(key)?.0.kind != ModelRecordKind::Counter {
            return Err(VersionError::InvalidEncoding("not a model counter"));
        }
        Ok(())
    }
}

pub fn decode_counter(value: &[u8]) -> VersionResult<i64> {
    value
        .try_into()
        .map(i64::from_be_bytes)
        .map_err(|_| VersionError::InvalidEncoding("invalid model counter width"))
}

pub fn add_counter(value: Option<&[u8]>, delta: i64) -> VersionResult<i64> {
    value
        .map(decode_counter)
        .transpose()?
        .unwrap_or_default()
        .checked_add(delta)
        .ok_or(VersionError::CounterOverflow)
}

impl RecordDeltaLayout<i64> for ModelRecordKey {
    fn decode(&self, key: &[u8], value: &[u8], control: &StorageReadControl) -> VersionResult<i64> {
        control.check()?;
        Self::counter(key)?;
        decode_counter(value)
    }
    fn encode(
        &self,
        key: &[u8],
        _template: &[u8],
        state: &i64,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        control.check()?;
        Self::counter(key)?;
        let mut encoded = BudgetedVec::new(control.memory());
        encoded.extend_from_slice(&state.to_be_bytes())?;
        Ok(encoded)
    }
}
