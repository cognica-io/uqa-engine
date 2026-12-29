//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog row input retains one provider view and consumes one merged record slot.

use crate::{
    key_value::KeyValueRead, read_control::StorageReadControl, StorageBackendError,
    StorageBackendResult,
};
use std::sync::Arc;
use uqa_core::memory::{Budgeted, BudgetedString, BudgetedVec};

pub mod index;
pub mod metadata;
pub(crate) mod relation_security;
pub mod statistics;
pub(crate) mod strings;
pub mod table;

#[derive(Clone, Copy, Debug)]
pub struct CatalogInputLimits {
    pub maximum_key_bytes: usize,
    pub maximum_value_bytes: usize,
}

impl CatalogInputLimits {
    /// Reject an empty physical record window before opening its provider boundary.
    pub fn validate(self) -> StorageBackendResult<()> {
        if self.maximum_key_bytes == 0 || self.maximum_value_bytes == 0 {
            return Err(invalid("zero catalog record limit"));
        }
        Ok(())
    }
}

/// A tombstone or a provider-owned absent text field consumes one slot without returning a row.
#[derive(Debug)]
pub enum CatalogInputStep<T> {
    Pending,
    Row(Budgeted<T>),
    Complete,
}

/// Decode the selected physical representation with its existing catalog predicates. The callback cannot reenter persistence or invoke user code.
pub type CatalogRowDecoder<T> =
    fn(&[u8], &[u8], &StorageReadControl) -> StorageBackendResult<Option<Budgeted<T>>>;

/// Decode a key-only catalog family without observing or allocating its ignored value.
pub type CatalogKeyDecoder<T> =
    fn(&[u8], &StorageReadControl) -> StorageBackendResult<Option<Budgeted<T>>>;

enum Decoder<T> {
    Row(CatalogRowDecoder<T>),
    Key(CatalogKeyDecoder<T>),
}

/// Select a live key before reading its value. The selection preserves original physical key validation and cannot reenter persistence.
pub type CatalogKeyFilter = fn(&[u8], &StorageReadControl) -> StorageBackendResult<bool>;
pub type CatalogKeyPrefixFilter =
    fn(&[u8], &str, &StorageReadControl) -> StorageBackendResult<bool>;

/// Select a key after releasing the physical scan, using the same retained
/// view to resolve records that determine whether its owner is visible.
pub type CatalogSnapshotFilter =
    fn(&dyn KeyValueRead, &[u8], &StorageReadControl) -> StorageBackendResult<bool>;

enum Selection {
    Key(CatalogKeyFilter),
    Prefix(BudgetedString, CatalogKeyPrefixFilter),
    Snapshot(CatalogSnapshotFilter),
}

pub struct CatalogInput<T> {
    state: State<T>,
}

enum State<T> {
    Reading(Budgeted<Box<Input<T>>>),
    Complete,
    Failed,
}

struct Input<T> {
    records: CatalogRecords,
    decode: Decoder<T>,
}

/// Selection on a retained view. The consumer can borrow each value during
/// the visit or decode an owned row for a resumable input.
pub struct CatalogRecords {
    read: Arc<dyn KeyValueRead + Send + Sync>,
    prefix: BudgetedVec<u8>,
    after: Option<BudgetedVec<u8>>,
    select: Option<Selection>,
    limits: CatalogInputLimits,
    control: StorageReadControl,
}

impl<T> CatalogInput<T> {
    pub(crate) fn shares_context(&self, control: &StorageReadControl) -> bool {
        match &self.state {
            State::Reading(input) => input.records.control.shares_context(control),
            State::Complete => true,
            State::Failed => false,
        }
    }

    /// Complete an absent catalog owner without retaining a provider view or allocating a cursor.
    pub fn empty(
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        control.check()?;
        limits.validate()?;
        Ok(Self {
            state: State::Complete,
        })
    }

    /// Retain an already selected native view without enumerating records. Versioned providers supply the same committed/private view to key selection and bounded value reads. Physical key order is preserved; consumers that require name order retain and order the complete decoded catalog in their owning layer.
    pub fn new(
        read: Arc<dyn KeyValueRead + Send + Sync>,
        prefix: &[u8],
        decode: CatalogRowDecoder<T>,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        Self::create(read, prefix, None, Decoder::Row(decode), limits, control)
    }

    /// Consume the same merged key slots and tombstones as row input while never materializing values.
    pub fn new_keys(
        read: Arc<dyn KeyValueRead + Send + Sync>,
        prefix: &[u8],
        decode: CatalogKeyDecoder<T>,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        Self::create(read, prefix, None, Decoder::Key(decode), limits, control)
    }

    /// Retain the same bounded stream while rejecting unrelated keys before any value read. Each rejected live key still consumes its one physical slot.
    pub fn new_filtered(
        read: Arc<dyn KeyValueRead + Send + Sync>,
        prefix: &[u8],
        select: CatalogKeyFilter,
        decode: CatalogRowDecoder<T>,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        Self::create(
            read,
            prefix,
            Some(Selection::Key(select)),
            Decoder::Row(decode),
            limits,
            control,
        )
    }

    /// Filter a decoded key prefix before reading a value. The original provider order and one-slot polling are retained, and the prefix allocation belongs to the cursor's original allowance.
    pub fn new_prefix_filtered(
        read: Arc<dyn KeyValueRead + Send + Sync>,
        prefix: &[u8],
        selection: (&str, CatalogKeyPrefixFilter),
        decode: CatalogRowDecoder<T>,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        control.check_value_size(selection.0.len(), limits.maximum_key_bytes)?;
        let mut selected = BudgetedString::new(control.memory());
        selected.push_str(selection.0)?;
        Self::create(
            read,
            prefix,
            Some(Selection::Prefix(selected, selection.1)),
            Decoder::Row(decode),
            limits,
            control,
        )
    }

    fn create(
        read: Arc<dyn KeyValueRead + Send + Sync>,
        prefix: &[u8],
        select: Option<Selection>,
        decode: Decoder<T>,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        CatalogRecords::create(read, prefix, select, limits, control)?.into_input(decode)
    }

    /// Consume at most one merged record slot, including tombstones, and at most one size-checked value. Errors and unwinds retire the original view and position; a failed input cannot resume. Completion closes the view before returning and remains idempotent.
    pub fn advance(&mut self) -> StorageBackendResult<CatalogInputStep<T>> {
        match self.state {
            State::Complete => return Ok(CatalogInputStep::Complete),
            State::Failed => return Err(invalid("catalog record input is finished")),
            State::Reading(_) => (),
        }
        let State::Reading(mut input) = std::mem::replace(&mut self.state, State::Failed) else {
            unreachable!()
        };
        let step = input.as_mut().advance()?;
        self.state = if matches!(step, CatalogInputStep::Complete) {
            drop(input);
            State::Complete
        } else {
            State::Reading(input)
        };
        Ok(step)
    }
}

impl<T> Input<T> {
    fn advance(&mut self) -> StorageBackendResult<CatalogInputStep<T>> {
        let mut row = None;
        let consumed = self.records.advance(|records, key| {
            match &self.decode {
                Decoder::Key(decode) => row = decode(key, &records.control)?,
                Decoder::Row(decode) => records.visit_value(key, |key, value, control| {
                    row = decode(key, value, control)?;
                    Ok(())
                })?,
            }
            Ok(())
        })?;
        if !consumed {
            return Ok(CatalogInputStep::Complete);
        }
        Ok(row.map_or(CatalogInputStep::Pending, CatalogInputStep::Row))
    }
}

impl CatalogRecords {
    /// The retained reader covers the row prefix and the filter's visibility inputs.
    pub fn new_snapshot_filtered(
        read: Arc<dyn KeyValueRead + Send + Sync>,
        prefix: &[u8],
        select: CatalogSnapshotFilter,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        Self::create(
            read,
            prefix,
            Some(Selection::Snapshot(select)),
            limits,
            control,
        )
    }

    fn create(
        read: Arc<dyn KeyValueRead + Send + Sync>,
        prefix: &[u8],
        select: Option<Selection>,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        control.check()?;
        read.control().check()?;
        limits.validate()?;
        control.check_value_size(prefix.len(), limits.maximum_key_bytes)?;
        let mut owned_prefix = BudgetedVec::new(control.memory());
        owned_prefix.extend_from_slice(prefix)?;
        Ok(Self {
            read,
            prefix: owned_prefix,
            after: None,
            select,
            limits,
            control: control.clone(),
        })
    }

    pub fn rows<T>(self, decode: CatalogRowDecoder<T>) -> StorageBackendResult<CatalogInput<T>> {
        self.into_input(Decoder::Row(decode))
    }

    fn into_input<T>(self, decode: Decoder<T>) -> StorageBackendResult<CatalogInput<T>> {
        let memory = self.control.memory().reserve(size_of::<Input<T>>())?;
        Ok(CatalogInput {
            state: State::Reading(Budgeted::new(
                Box::new(Input {
                    records: self,
                    decode,
                }),
                memory,
            )),
        })
    }

    /// Deliver selected values while the provider lends their bytes. The
    /// visitor must not reenter persistence.
    pub fn visit(
        self,
        mut visit: impl FnMut(&[u8], &[u8], &StorageReadControl) -> StorageBackendResult<()>,
    ) -> StorageBackendResult<()> {
        self.visit_while_after(None, |key, value, control| {
            visit(key, value, control)?;
            Ok(true)
        })
    }

    /// Resume strictly after an encoded key. Stop before reading another
    /// record once the visitor returns false, preserving visibility filters.
    pub fn visit_while_after(
        mut self,
        after: Option<BudgetedVec<u8>>,
        mut visit: impl FnMut(&[u8], &[u8], &StorageReadControl) -> StorageBackendResult<bool>,
    ) -> StorageBackendResult<()> {
        self.after = after;
        let mut more = true;
        while more
            && self.advance(|records, key| {
                records.visit_value(key, |key, value, control| {
                    more = visit(key, value, control)?;
                    Ok(())
                })
            })?
        {}
        Ok(())
    }

    fn visit_value(
        &self,
        key: &[u8],
        mut visit: impl FnMut(&[u8], &[u8], &StorageReadControl) -> StorageBackendResult<()>,
    ) -> StorageBackendResult<()> {
        self.read.visit_value_bounded(
            key,
            self.limits.maximum_value_bytes,
            &self.control,
            &mut |value| {
                let value = value.ok_or_else(|| invalid("selected catalog record is absent"))?;
                visit(key, value, &self.control)
            },
        )
    }

    /// Consume one slot, including hidden keys and tombstones. Only the end
    /// of the selected prefix returns false.
    fn advance(
        &mut self,
        visit: impl FnOnce(&Self, &[u8]) -> StorageBackendResult<()>,
    ) -> StorageBackendResult<bool> {
        self.control.check()?;
        self.read.control().check()?;
        let mut next = None;
        self.read.visit_record_keys_after(
            &self.prefix,
            self.after.as_deref(),
            1,
            &self.control,
            &mut |key, live| {
                self.control
                    .check_value_size(key.len(), self.limits.maximum_key_bytes)?;
                let mut owned = BudgetedVec::new(self.control.memory());
                owned.extend_from_slice(key)?;
                next = Some((owned, live));
                Ok(())
            },
        )?;
        let Some((key, live)) = next else {
            self.control.check()?;
            self.read.control().check()?;
            return Ok(false);
        };
        self.after = Some(key);
        let key = self.after.as_deref().expect("selected record key");
        let selected = live
            && match &self.select {
                None => true,
                Some(Selection::Key(select)) => select(key, &self.control)?,
                Some(Selection::Prefix(prefix, select)) => select(key, prefix, &self.control)?,
                Some(Selection::Snapshot(select)) => {
                    select(self.read.as_ref(), key, &self.control)?
                }
            };
        if selected {
            visit(self, key)?;
        }
        self.control.check()?;
        self.read.control().check()?;
        Ok(true)
    }
}

fn invalid(message: &'static str) -> StorageBackendError {
    StorageBackendError::Other(message.into())
}
