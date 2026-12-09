//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Owners choose the publication method while assigning a slot. Every observer reads that immutable choice before accessing the request fields.

use super::{invalid, Field, Lock, Record, Word, SIGNATURE};
use crate::native_file::{read_exact_at, write_all_at};
use std::{fs::File, io};
use uqa_core::{io_usage::active::FileObservationError, memory::ProductionControl};

const POSITIONED: u64 = 0;
const MAPPED: u64 = 1;
pub(super) enum Access {
    Positioned,
    #[cfg(all(
        any(target_os = "linux", target_os = "macos"),
        target_has_atomic = "64"
    ))]
    Mapped(super::mapping::Mapping),
}

impl Access {
    pub(super) fn claim(file: &File) -> Self {
        #[cfg(all(
            any(target_os = "linux", target_os = "macos"),
            target_has_atomic = "64"
        ))]
        if let Ok(mapping) = super::mapping::Mapping::create(file) {
            return Self::Mapped(mapping);
        }
        let _ = file;
        Self::Positioned
    }

    fn open(file: &File) -> io::Result<Self> {
        let mut prefix = [[0; size_of::<Word>()]; Field::Revision as usize];
        read_exact_at(file, prefix.as_flattened_mut(), 0)?;
        if prefix[Field::Signature as usize] != SIGNATURE {
            return Err(invalid());
        }
        match u64::from_le_bytes(prefix[Field::Mode as usize]) {
            POSITIONED => Ok(Self::Positioned),
            #[cfg(all(
                any(target_os = "linux", target_os = "macos"),
                target_has_atomic = "64"
            ))]
            MAPPED => super::mapping::Mapping::attach(file).map(Self::Mapped),
            #[cfg(not(all(
                any(target_os = "linux", target_os = "macos"),
                target_has_atomic = "64"
            )))]
            MAPPED => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "cannot observe mapped I/O slots on this platform",
            )),
            _ => Err(invalid()),
        }
    }

    pub(super) fn positioned(&self) -> bool {
        matches!(self, Self::Positioned)
    }

    pub(super) fn record_mode(&self, file: &File) -> io::Result<()> {
        let mode = if self.positioned() {
            POSITIONED
        } else {
            MAPPED
        };
        write_all_at(file, &mode.to_le_bytes(), Field::Mode.offset())
    }

    pub(super) fn metadata(&self, file: &File, record: &Record) -> io::Result<()> {
        match self {
            Self::Positioned => write_all_at(
                file,
                record.0[Field::Generation as usize..].as_flattened(),
                Field::Generation.offset(),
            ),
            #[cfg(all(
                any(target_os = "linux", target_os = "macos"),
                target_has_atomic = "64"
            ))]
            Self::Mapped(mapping) => {
                mapping.replace(record);
                Ok(())
            }
        }
    }

    pub(super) fn state(&self, file: &File, word: Word) -> io::Result<()> {
        match self {
            Self::Positioned => write_all_at(file, &word, Field::State.offset()),
            #[cfg(all(
                any(target_os = "linux", target_os = "macos"),
                target_has_atomic = "64"
            ))]
            Self::Mapped(mapping) => {
                mapping.set_state(word);
                Ok(())
            }
        }
    }

    /// Protect the variable path until the caller has copied it. A main-file request fits entirely in a coherent fixed record.
    pub(super) fn snapshot<'f>(
        file: &'f File,
        owner: &File,
        control: &ProductionControl<'_>,
    ) -> Result<Option<(Record, Option<Lock<'f>>)>, FileObservationError> {
        let _ = owner;
        // Windows enforces the writer's lock on the header as well as the payload.
        let prefix_guard = cfg!(windows)
            .then(|| Lock::read(file, control))
            .transpose()?;
        match Self::open(file)? {
            Self::Positioned => {
                let guard = match prefix_guard {
                    Some(guard) => guard,
                    None => Lock::read(file, control)?,
                };
                Ok(Some((Record::read(file)?, Some(guard))))
            }
            #[cfg(all(
                any(target_os = "linux", target_os = "macos"),
                target_has_atomic = "64"
            ))]
            Self::Mapped(mapping) => {
                let Some(first) = mapping.snapshot(owner, control)? else {
                    return Ok(None);
                };
                if first.number(Field::PathLength) == 0
                    || super::decode_state(first.0[Field::State as usize])?.is_none()
                {
                    return Ok(Some((first, None)));
                }
                let guard = Lock::read(file, control)?;
                Ok(mapping
                    .snapshot(owner, control)?
                    .map(|record| (record, Some(guard))))
            }
        }
    }
}
