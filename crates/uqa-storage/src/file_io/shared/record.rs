//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The fixed record contains request metadata and its completion word. Only a secondary file needs a stored pathname, in the host's native representation.

mod access;
#[cfg(all(
    any(target_os = "linux", target_os = "macos"),
    target_has_atomic = "64"
))]
mod mapping;
#[cfg(test)]
mod tests;

use super::files::Lock;
use crate::native_file::{read_exact_at, write_all_at};
use access::Access;
use std::{
    ffi::OsString,
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
use uqa_core::{
    io_usage::active::{
        ActiveFileIO, FileIOState, FileObservationError, FileOperation, FileResult, FileTransfer,
        FileTransferFlags,
    },
    memory::{Produced, ProductionControl},
};

const SIGNATURE: [u8; 8] = *b"UQAAIO01";
type Word = [u8; 8];
#[repr(usize)]
#[derive(Clone, Copy)]
enum Field {
    Signature,
    Mode,
    Revision,
    Generation,
    PID,
    Attributes,
    Offset,
    Length,
    HandleData,
    PathLength,
    State,
}
impl Field {
    const fn offset(self) -> u64 {
        (self as usize * size_of::<Word>()) as u64
    }
}
const FIELDS: usize = Field::State as usize + 1;
const RECORD_BYTES: usize = FIELDS * size_of::<Word>();

// Request states and outcomes have one encoding in this transient format.
const IDLE: u8 = 0;
const HANDED_OUT: u8 = 1;
const DEFINED: u8 = 2;
const SUBMITTED: u8 = 3;
const COMPLETED_IO: u8 = 4;
const COMPLETED_SHARED: u8 = 5;
const COMPLETED_LOCAL: u8 = 6;
const OK: u8 = 1;
const PARTIAL: u8 = 2;
const ERROR: u8 = 3;
const READ: u8 = 1;
const WRITE: u8 = 2;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid active I/O slot record")
}

fn state_word(state: Option<FileIOState>) -> Word {
    let (phase, raw, outcome) = match state {
        None => (IDLE, 0_i32, None),
        Some(FileIOState::HandedOut) => (HANDED_OUT, 0, None),
        Some(FileIOState::Defined) => (DEFINED, 0, None),
        Some(FileIOState::Submitted) => (SUBMITTED, 0, None),
        Some(FileIOState::CompletedIO(raw)) => (COMPLETED_IO, raw, None),
        Some(FileIOState::CompletedShared(raw, outcome)) => (COMPLETED_SHARED, raw, Some(outcome)),
        Some(FileIOState::CompletedLocal(raw, outcome)) => (COMPLETED_LOCAL, raw, Some(outcome)),
    };
    let mut word = [0; 8];
    word[0] = phase;
    word[1] = match outcome {
        None => 0,
        Some(FileResult::Ok) => OK,
        Some(FileResult::Partial) => PARTIAL,
        Some(FileResult::Error) => ERROR,
    };
    word[4..].copy_from_slice(&raw.to_le_bytes());
    word
}

fn decode_state(word: Word) -> io::Result<Option<FileIOState>> {
    let raw = i32::from_le_bytes(word[4..].try_into().expect("four-byte result"));
    let outcome = match word[1] {
        0 => None,
        OK => Some(FileResult::Ok),
        PARTIAL => Some(FileResult::Partial),
        ERROR => Some(FileResult::Error),
        _ => return Err(invalid()),
    };
    let state = match (word[0], outcome) {
        (IDLE, None) => None,
        (HANDED_OUT, None) => Some(FileIOState::HandedOut),
        (DEFINED, None) => Some(FileIOState::Defined),
        (SUBMITTED, None) => Some(FileIOState::Submitted),
        (COMPLETED_IO, None) => Some(FileIOState::CompletedIO(raw)),
        (COMPLETED_SHARED, Some(outcome)) => Some(FileIOState::CompletedShared(raw, outcome)),
        (COMPLETED_LOCAL, Some(outcome)) => Some(FileIOState::CompletedLocal(raw, outcome)),
        _ => return Err(invalid()),
    };
    if state_word(state) != word {
        return Err(invalid());
    }
    Ok(state)
}

struct Record([Word; FIELDS]);

impl Record {
    fn idle(generation: u64) -> Self {
        let mut record = Self([[0; 8]; FIELDS]);
        record.0[Field::Signature as usize] = SIGNATURE;
        record.0[Field::Generation as usize] = generation.to_le_bytes();
        record
    }
    fn number(&self, field: Field) -> u64 {
        u64::from_le_bytes(self.0[field as usize])
    }
    fn read(file: &File) -> io::Result<Self> {
        let mut record = Self([[0; 8]; FIELDS]);
        read_exact_at(file, record.0.as_flattened_mut(), 0)?;
        if record.0[Field::Signature as usize] != SIGNATURE {
            return Err(invalid());
        }
        Ok(record)
    }
    fn write(&self, file: &File) -> io::Result<()> {
        write_all_at(file, self.0.as_flattened(), 0)
    }
    fn metadata(row: &ActiveFileIO, path_length: usize) -> io::Result<Self> {
        let mut record = Self::idle(row.generation);
        record.0[Field::State as usize] = state_word(Some(row.state));
        if let Some(pid) = row.pid {
            record.0[Field::PID as usize] =
                (u64::from(u32::from_ne_bytes(pid.to_ne_bytes())) + 1).to_le_bytes();
        }
        if let Some(transfer) = &row.transfer {
            let op = match transfer.operation {
                FileOperation::Read => READ,
                FileOperation::Write => WRITE,
            };
            let flags = transfer.flags;
            record.0[Field::Attributes as usize] = [
                op,
                u8::from(flags.synchronous),
                u8::from(flags.local_memory),
                u8::from(flags.buffered),
                0,
                0,
                0,
                0,
            ];
            record.0[Field::Offset as usize] = transfer.offset.to_le_bytes();
            for (field, size) in [
                (Field::Length, transfer.length),
                (Field::HandleData, transfer.handle_data_len),
                (Field::PathLength, path_length),
            ] {
                record.0[field as usize] =
                    u64::try_from(size).map_err(|_| invalid())?.to_le_bytes();
            }
        }
        Ok(record)
    }
}

pub(super) struct Writer {
    file: File,
    access: Access,
    database: Arc<Path>,
    first_generation: u64,
    secondary_path: Option<(Arc<Path>, usize)>,
}

impl Writer {
    pub(super) fn claim(file: File, database: Arc<Path>) -> io::Result<Self> {
        // Assignment holds the allocator lock. No previous owner or observer can be using this record.
        let generation = if file.metadata()?.len() < RECORD_BYTES as u64 {
            0
        } else {
            Record::read(&file)?
                .number(Field::Generation)
                .wrapping_add(1)
        };
        Record::idle(generation).write(&file)?;
        file.set_len(RECORD_BYTES as u64)?;
        let access = Access::claim(&file);
        access.record_mode(&file)?;
        Ok(Self {
            file,
            access,
            database,
            first_generation: generation,
            secondary_path: None,
        })
    }
    pub(super) fn first_generation(&self) -> u64 {
        self.first_generation
    }
    pub(super) fn publish(&mut self, row: &ActiveFileIO) -> io::Result<()> {
        if matches!(row.state, FileIOState::HandedOut | FileIOState::Defined) {
            let secondary = row
                .transfer
                .as_ref()
                .map(|transfer| &transfer.path)
                .filter(|path| **path != self.database);
            let cached = secondary.and_then(|path| {
                self.secondary_path
                    .as_ref()
                    .filter(|(saved, _)| saved == path)
                    .map(|(_, length)| *length)
            });
            let _locked = (self.access.positioned() || (secondary.is_some() && cached.is_none()))
                .then(|| Lock::exclusive(&self.file))
                .transpose()?;
            let length = match (secondary, cached) {
                (_, Some(length)) => length,
                (Some(path), None) => {
                    let length = write_path(&self.file, path)?;
                    self.secondary_path = Some((Arc::clone(path), length));
                    length
                }
                (None, None) => 0,
            };
            return self
                .access
                .metadata(&self.file, &Record::metadata(row, length)?);
        }
        let _locked = self
            .access
            .positioned()
            .then(|| Lock::exclusive(&self.file))
            .transpose()?;
        self.access.state(&self.file, state_word(Some(row.state)))
    }
    pub(super) fn clear(&mut self) -> io::Result<()> {
        let _locked = self
            .access
            .positioned()
            .then(|| Lock::exclusive(&self.file))
            .transpose()?;
        self.access.state(&self.file, state_word(None))
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // The slot retains at most one secondary pathname for repeated WAL or journal I/O. An idle state hides it. Release the tail before returning the native lease.
        if self.secondary_path.is_some() {
            if let Ok(_guard) = Lock::exclusive(&self.file) {
                if self.access.state(&self.file, state_word(None)).is_ok() {
                    let _ = self.file.set_len(RECORD_BYTES as u64);
                }
            }
        }
    }
}

#[cfg(unix)]
fn write_path(file: &File, path: &Path) -> io::Result<usize> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    write_all_at(file, bytes, RECORD_BYTES as u64)?;
    Ok(bytes.len())
}
#[cfg(windows)]
fn write_path(file: &File, path: &Path) -> io::Result<usize> {
    use std::os::windows::ffi::OsStrExt;
    let bytes: Vec<_> = path
        .as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect();
    write_all_at(file, &bytes, RECORD_BYTES as u64)?;
    Ok(bytes.len())
}
#[cfg(unix)]
fn decode_path(bytes: Vec<u8>) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    if bytes.contains(&0) {
        return Err(invalid());
    }
    Ok(PathBuf::from(OsString::from_vec(bytes)))
}
#[cfg(windows)]
fn decode_path(bytes: Vec<u8>) -> io::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let (units, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() || units.contains(&[0, 0]) {
        return Err(invalid());
    }
    let wide: Vec<_> = units.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
    Ok(PathBuf::from(OsString::from_wide(&wide)))
}

pub(super) fn read(
    file: &File,
    owner: &File,
    database: &Arc<Path>,
    id: usize,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ActiveFileIO>>, FileObservationError> {
    let Some((record, _guard)) = Access::snapshot(file, owner, control)? else {
        return Ok(None);
    };
    let Some(state) = decode_state(record.0[Field::State as usize])? else {
        return Ok(None);
    };
    let mut memory = control.empty_reservation();
    let transfer = if state == FileIOState::HandedOut {
        None
    } else {
        let [op, synchronous, local, buffered, 0, 0, 0, 0] = record.0[Field::Attributes as usize]
        else {
            return Err(invalid().into());
        };
        let operation = match op {
            READ => FileOperation::Read,
            WRITE => FileOperation::Write,
            _ => return Err(invalid().into()),
        };
        if synchronous > 1 || local > 1 || buffered > 1 {
            return Err(invalid().into());
        }
        let length = usize::try_from(record.number(Field::PathLength)).map_err(|_| invalid())?;
        let path = if length == 0 {
            Arc::clone(database)
        } else {
            let available = file.metadata()?.len();
            if (RECORD_BYTES as u64)
                .checked_add(length as u64)
                .is_none_or(|needed| needed > available)
            {
                return Err(invalid().into());
            }
            // Native decoding and the retained Arc can coexist with the input. Windows may expand each UTF-16 unit to three encoded bytes.
            let expanded = length.checked_mul(2).ok_or_else(invalid)?;
            let _scratch = control.reserve(expanded)?;
            memory = control.reserve(
                expanded
                    .checked_add(2 * size_of::<usize>())
                    .ok_or_else(invalid)?,
            )?;
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(length).map_err(io::Error::other)?;
            bytes.resize(length, 0);
            read_exact_at(file, &mut bytes, RECORD_BYTES as u64)?;
            Arc::from(decode_path(bytes)?)
        };
        Some(FileTransfer {
            path,
            operation,
            offset: record.number(Field::Offset),
            length: usize::try_from(record.number(Field::Length)).map_err(|_| invalid())?,
            handle_data_len: usize::try_from(record.number(Field::HandleData))
                .map_err(|_| invalid())?,
            flags: FileTransferFlags {
                synchronous: synchronous != 0,
                local_memory: local != 0,
                buffered: buffered != 0,
            },
        })
    };
    let pid = record
        .number(Field::PID)
        .checked_sub(1)
        .map(|bits| {
            u32::try_from(bits)
                .map(|bits| i32::from_ne_bytes(bits.to_ne_bytes()))
                .map_err(|_| invalid())
        })
        .transpose()?;
    Ok(Some(control.finish(
        ActiveFileIO {
            id,
            pid,
            generation: record.number(Field::Generation),
            state,
            transfer,
        },
        memory,
    )?))
}
