//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! One writer publishes each slot. A sequence number spans assignment and definition; later phases change only the aligned state word.

use super::{Field, Record, Word, FIELDS, RECORD_BYTES};
use crate::{file_io::shared::files, native_file::SharedFileMapping};
use std::{
    fs::File,
    io,
    sync::atomic::{AtomicU64, Ordering},
};
use uqa_core::{io_usage::active::FileObservationError, memory::ProductionControl};

pub(super) struct Mapping(SharedFileMapping);

impl Mapping {
    pub(super) fn create(file: &File) -> io::Result<Self> {
        SharedFileMapping::new(file, RECORD_BYTES).map(Self)
    }
    pub(super) fn attach(file: &File) -> io::Result<Self> {
        SharedFileMapping::map_reserved(file, RECORD_BYTES).map(Self)
    }
    #[allow(unsafe_code)]
    fn word(&self, index: usize) -> &AtomicU64 {
        // SAFETY: the allocation gate prevents rebinding until all readers detach. While an owner lives the fixed prefix never shrinks and all mutable words are accessed atomically at their aligned offsets.
        unsafe { self.0.atomic_word(index * size_of::<Word>()) }
            .expect("a slot mapping covers all of its aligned words")
    }
    pub(super) fn replace(&self, record: &Record) {
        let revision = self.word(Field::Revision as usize);
        let sequence = revision.load(Ordering::Relaxed);
        revision.store(sequence.wrapping_add(1), Ordering::SeqCst);
        for index in Field::Generation as usize..FIELDS {
            self.word(index)
                .store(u64::from_ne_bytes(record.0[index]), Ordering::SeqCst);
        }
        revision.store(sequence.wrapping_add(2), Ordering::SeqCst);
    }
    pub(super) fn set_state(&self, state: Word) {
        self.word(Field::State as usize)
            .store(u64::from_ne_bytes(state), Ordering::SeqCst);
    }
    pub(super) fn snapshot(
        &self,
        owner: &File,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Record>, FileObservationError> {
        let revision = self.word(Field::Revision as usize);
        loop {
            control.check()?;
            let before = revision.load(Ordering::SeqCst);
            if before & 1 == 0 {
                let mut record = Record::idle(0);
                for index in Field::Generation as usize..FIELDS {
                    record.0[index] = self.word(index).load(Ordering::SeqCst).to_ne_bytes();
                }
                if before == revision.load(Ordering::SeqCst) {
                    return Ok(Some(record));
                }
            }
            // A process can die halfway through publishing metadata, leaving an odd revision forever.
            if files::unowned(owner)? {
                return Ok(None);
            }
            std::thread::yield_now();
        }
    }
}
