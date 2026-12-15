//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database-wide replication origin identities. The local number is an `OID`
//! in SQL and a bounded `RepOriginId` in the transaction and recovery records.

use super::named_definitions::{
    sealed, CapturedNamedDefinitions, NamedDefinitions, StoredDefinition,
};
use crate::SQLError;
use std::num::NonZeroU32;
use uqa_core::catalog_identity::ReplicationOriginNumber;
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

pub const ORIGIN_NAME_INDEX: &str = "pg_replication_origin_roname_index";

pub type ReplicationOrigins = NamedDefinitions<ReplicationOriginID>;
pub type CapturedReplicationOrigins = CapturedNamedDefinitions<ReplicationOriginID>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReplicationOriginID(ReplicationOriginNumber);

impl ReplicationOriginID {
    /// The shared origin catalog stores names inline and measures UTF-8 bytes.
    pub const MAX_NAME_BYTES: usize = 512;
    pub const ANY: &'static str = "any";
    pub const NONE: &'static str = "none";

    pub fn from_oid(oid: u32) -> Option<Self> {
        ReplicationOriginNumber::try_from(u16::try_from(oid).ok()?)
            .ok()
            .map(Self)
    }

    pub const fn number(self) -> ReplicationOriginNumber {
        self.0
    }

    pub fn oid(self) -> NonZeroU32 {
        self.0.oid()
    }

    pub fn valid_name(name: &str) -> bool {
        name.len() <= Self::MAX_NAME_BYTES && !name.contains('\0')
    }

    pub fn validate_creation(name: &str) -> Result<(), SQLError> {
        if Self::reserved_name(name) {
            return Err(SQLError::Diagnostic {
                sqlstate: "42939".into(),
                message: format!("replication origin name \"{name}\" is reserved"),
                detail: Some(format!(
                    "Origin names \"{}\", \"{}\", and names starting with \"{}\" are reserved.",
                    Self::ANY,
                    Self::NONE,
                    super::name::RESERVED_PREFIX,
                )),
                hint: None,
            });
        }
        if !Self::valid_name(name) {
            return Err(SQLError::Diagnostic {
                sqlstate: "54000".into(),
                message: "replication origin name is too long".into(),
                detail: Some(format!(
                    "Replication origin names must be no longer than {} bytes.",
                    Self::MAX_NAME_BYTES
                )),
                hint: None,
            });
        }
        Ok(())
    }

    pub fn subscription_name(subscription: NonZeroU32) -> String {
        format!("{}{subscription}", super::name::RESERVED_PREFIX)
    }

    pub fn valid_filter(name: &str) -> bool {
        name.eq_ignore_ascii_case(Self::ANY) || name.eq_ignore_ascii_case(Self::NONE)
    }

    fn reserved_name(name: &str) -> bool {
        Self::valid_filter(name) || super::name::is_reserved(name)
    }
}

impl ReplicationOrigins {
    /// Among n entries, at least one number in 1..=n+1 is free unless the
    /// namespace is full. Ignore high, sparse entries when sizing the bitmap.
    pub fn first_available(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<ReplicationOriginID>, SQLError> {
        let limit = (self.len() + 1).min(usize::from(ReplicationOriginNumber::MAX));
        let bits = u64::BITS as usize;
        let words = limit.div_ceil(bits);
        let mut taken = ProductionVec::new(*control);
        taken.reserve(words)?;
        for _ in 0..words {
            taken.push_copy(0_u64)?;
        }
        let taken = taken.as_mut_slice();
        for origin in self.values() {
            control.check()?;
            let index = usize::from(origin.0.get()) - 1;
            if index < limit {
                taken[index / bits] |= 1 << (index % bits);
            }
        }
        for (index, &word) in taken.iter().enumerate() {
            if word != u64::MAX {
                let free = index * bits + word.trailing_ones() as usize + 1;
                return Ok(u32::try_from(free)
                    .ok()
                    .and_then(ReplicationOriginID::from_oid));
            }
        }
        Ok(None)
    }

    pub fn read_origin(
        &mut self,
        name: &str,
        record: &str,
        control: &ProductionControl<'_>,
    ) -> Result<NonZeroU32, SQLError> {
        let id = record
            .parse::<u32>()
            .ok()
            .and_then(ReplicationOriginID::from_oid)
            .ok_or_else(crate::ast::stored_input::invalid)?;
        self.insert_named_record(name, id.copy_definition(control)?, control)?;
        Ok(id.oid())
    }
}

impl sealed::Definition for ReplicationOriginID {}
impl StoredDefinition for ReplicationOriginID {
    fn is_temporary(&self, _: &str) -> bool {
        false
    }

    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        Ok(control.finish(*self, control.empty_reservation())?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_core::{memory::MemoryBudget, CancellationToken};

    #[test]
    fn allocation_reuses_gaps_across_bitmap_words_without_renumbering_sparse_ids() {
        let mut origins = ReplicationOrigins::new();
        let highest = u32::from(u16::MAX) - 1;
        let control = ProductionControl::uncontrolled();
        for oid in (1..=u64::BITS).chain([highest]) {
            origins
                .insert(oid.to_string(), ReplicationOriginID::from_oid(oid).unwrap())
                .unwrap();
        }
        let next = |registry: &ReplicationOrigins| {
            registry
                .first_available(&control)
                .unwrap()
                .unwrap()
                .oid()
                .get()
        };
        assert_eq!(next(&origins), u64::BITS + 1);
        let snapshot = origins.clone();
        origins.remove(&u64::BITS.to_string()).unwrap();
        assert_eq!(next(&origins), u64::BITS);
        assert_eq!(next(&snapshot), u64::BITS + 1);
        assert_eq!(
            origins.get(&highest.to_string()).unwrap().oid().get(),
            highest
        );
    }

    #[test]
    fn reserved_and_truncated_ids_cannot_enter_a_durable_registry() {
        let memory = MemoryBudget::new(1 << 16);
        let cancellation = CancellationToken::new();
        let mut origins = ReplicationOrigins::with_budget(&memory);
        let control = ProductionControl::new(&memory, &cancellation, &cancellation);
        for invalid in [0, u32::from(u16::MAX), u32::from(u16::MAX) + 2, u32::MAX] {
            assert!(origins
                .read_origin("bad", &invalid.to_string(), &control)
                .is_err());
        }
        assert!(origins.is_empty());
        origins.read_origin("", "1", &control).unwrap();
        assert!(origins.read_origin("", "2", &control).is_err());
        assert_eq!(origins.get("").unwrap().oid().get(), 1);
        drop(origins);
        assert_eq!(memory.used(), 0);
    }

    #[test]
    fn allocation_charges_scratch_and_honors_both_cancellation_owners() {
        let mut origins = ReplicationOrigins::new();
        origins
            .insert("held".into(), ReplicationOriginID::from_oid(1).unwrap())
            .unwrap();
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let small = MemoryBudget::new(1);
        let control = ProductionControl::new(&small, &original, &invoking);
        assert_eq!(
            origins.first_available(&control).unwrap_err().sqlstate(),
            Some("53200")
        );
        assert_eq!(small.used(), 0);
        for cancel_original in [true, false] {
            let memory = MemoryBudget::new(1 << 16);
            let original = CancellationToken::new();
            let invoking = CancellationToken::new();
            let control = ProductionControl::new(&memory, &original, &invoking);
            assert_eq!(
                origins
                    .first_available(&control)
                    .unwrap()
                    .unwrap()
                    .oid()
                    .get(),
                2
            );
            assert_eq!(memory.used(), 0);
            if cancel_original {
                original.cancel();
            } else {
                invoking.cancel();
            }
            assert_eq!(
                origins.first_available(&control).unwrap_err().sqlstate(),
                Some("57014")
            );
            assert_eq!(memory.used(), 0);
        }
    }
}
