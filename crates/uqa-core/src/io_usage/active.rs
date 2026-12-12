//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database-owned slots for physical file requests. A handle remains registered across the actual transfer and its completion, including a transfer performed synchronously.

use crate::memory::{Produced, ProductionControl, ProductionVec};
use crate::ValueRetentionError;
use parking_lot::Mutex;
use std::{io, path::Path, sync::Arc};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileOperation {
    Read,
    Write,
}

/// The caller owns one process-local buffer and transfers it at this byte offset in an ordinary buffered database file.
#[derive(Clone, Debug)]
pub struct FileTransfer {
    pub path: Arc<Path>,
    pub operation: FileOperation,
    pub offset: u64,
    pub length: usize,
    pub flags: FileTransferFlags,
    /// Provider-owned buffer identifiers supplied for completion.
    pub handle_data_len: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct FileTransferFlags {
    pub synchronous: bool,
    pub local_memory: bool,
    pub buffered: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileResult {
    Ok,
    Partial,
    Error,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileIOState {
    HandedOut,
    Defined,
    Submitted,
    CompletedIO(i32),
    CompletedShared(i32, FileResult),
    CompletedLocal(i32, FileResult),
}

#[derive(Clone, Debug)]
pub struct ActiveFileIO {
    pub pid: Option<i32>,
    pub id: usize,
    pub generation: u64,
    pub state: FileIOState,
    pub transfer: Option<FileTransfer>,
}

#[derive(Debug, thiserror::Error)]
pub enum FileObservationError {
    #[error(transparent)]
    Retention(#[from] ValueRetentionError),
    #[error("observe native file requests: {0}")]
    Native(#[from] io::Error),
}

/// The native owner holds a database-wide slot across local request reuse. Its first generation follows the previous owner, including after process exit.
pub trait PublishedFileSlot: Send {
    fn id(&self) -> usize;
    fn first_generation(&self) -> u64;
    fn publish(&mut self, row: &ActiveFileIO) -> io::Result<()>;
    fn clear(&mut self) -> io::Result<()>;
}

/// Native providers publish the same file-handle lifecycle used in memory. A snapshot includes all owners of the database.
pub trait SharedFileSlots: Send + Sync {
    fn allocate(&self) -> io::Result<Box<dyn PublishedFileSlot>>;
    fn snapshot(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<ActiveFileIO>>, FileObservationError>;
}

enum Slot {
    Idle {
        generation: u64,
        next: Option<usize>,
    },
    Active {
        row: ActiveFileIO,
        publication_error: Option<Arc<io::Error>>,
    },
}

struct Entry {
    slot: Slot,
    publisher: Option<Box<dyn PublishedFileSlot>>,
}

impl Entry {
    fn publish(&mut self) {
        let Some(publisher) = self.publisher.as_mut() else {
            return;
        };
        let result = match &self.slot {
            Slot::Active { row, .. } => publisher.publish(row),
            Slot::Idle { .. } => publisher.clear(),
        };
        if let Err(error) = result {
            // Releasing native ownership hides the last published row from peers. The provider must still return the result of its actual file operation.
            self.publisher = None;
            if let Slot::Active {
                publication_error, ..
            } = &mut self.slot
            {
                *publication_error = Some(Arc::new(error));
            }
        }
    }
}

#[derive(Default)]
struct Slots {
    entries: Vec<Entry>,
    first_idle: Option<usize>,
}

#[derive(Default)]
pub struct ActiveIORegistry {
    slots: Mutex<Slots>,
    shared: Option<Arc<dyn SharedFileSlots>>,
}

impl ActiveIORegistry {
    pub fn with_shared_slots(shared: Arc<dyn SharedFileSlots>) -> Self {
        Self {
            slots: Mutex::default(),
            shared: Some(shared),
        }
    }

    pub fn backend(self: &Arc<Self>, pid: i32) -> BackendIO {
        BackendIO {
            registry: Arc::clone(self),
            pid,
            reporter: None,
            timing: None,
        }
    }

    /// Copy each slot under its publication lock. Formatting, memory admission and cancellation run outside that lock.
    pub fn snapshot(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<ActiveFileIO>>, FileObservationError> {
        control.check()?;
        let count = self.slots.lock().entries.len();
        if let Some(shared) = &self.shared {
            for index in 0..count {
                control.check()?;
                if let Slot::Active {
                    publication_error: Some(error),
                    ..
                } = &self.slots.lock().entries[index].slot
                {
                    return Err(io::Error::new(error.kind(), Arc::clone(error)).into());
                }
            }
            return shared.snapshot(control);
        }
        let mut rows = ProductionVec::new(*control);
        for index in 0..count {
            control.check()?;
            let entry = match &self.slots.lock().entries[index].slot {
                Slot::Idle { .. } => continue,
                Slot::Active { row, .. } => row.clone(),
            };
            rows.push_produced(control.finish(entry, control.empty_reservation())?)?;
        }
        Ok(rows.finish()?)
    }

    fn acquire(&self, pid: Option<i32>) -> FileHandle<'_> {
        let mut slots = self.slots.lock();
        let index = if let Some(id) = slots.first_idle {
            let Slot::Idle { next, .. } = slots.entries[id].slot else {
                unreachable!("free list contains a live file request")
            };
            slots.first_idle = next;
            id
        } else {
            let index = slots.entries.len();
            slots.entries.push(Entry {
                slot: Slot::Idle {
                    generation: u64::MAX,
                    next: None,
                },
                publisher: None,
            });
            index
        };
        let entry = &mut slots.entries[index];
        let Slot::Idle { generation, .. } = entry.slot else {
            unreachable!("new request owns an idle slot")
        };
        let mut next_generation = generation.wrapping_add(1);
        let mut publication_error = None;
        if let Some(shared) = &self.shared {
            if entry.publisher.is_none() {
                match shared.allocate() {
                    Ok(publisher) => {
                        next_generation = publisher.first_generation();
                        entry.publisher = Some(publisher);
                    }
                    Err(error) => publication_error = Some(Arc::new(error)),
                }
            }
        }
        entry.slot = Slot::Active {
            row: ActiveFileIO {
                pid,
                id: entry
                    .publisher
                    .as_ref()
                    .map_or(index, |publisher| publisher.id()),
                generation: next_generation,
                state: FileIOState::HandedOut,
                transfer: None,
            },
            publication_error,
        };
        entry.publish();
        FileHandle {
            registry: self,
            id: index,
        }
    }
    pub(super) fn execute<R>(
        &self,
        pid: Option<i32>,
        transfer: FileTransfer,
        operation: impl FnOnce() -> R,
        raw_result: impl FnOnce(&R) -> Option<i32>,
    ) -> R {
        let length = transfer.length;
        let handle = self.acquire(pid);
        handle.update(|row| {
            row.transfer = Some(transfer);
            row.state = FileIOState::Defined;
        });
        handle.update(|row| row.state = FileIOState::Submitted);
        let result = operation();
        if let Some(raw) = raw_result(&result) {
            handle.update(|row| row.state = FileIOState::CompletedIO(raw));
            let status = match usize::try_from(raw) {
                Err(_) => FileResult::Error,
                Ok(count) if count == length => FileResult::Ok,
                Ok(_) => FileResult::Partial,
            };
            handle.update(|row| row.state = FileIOState::CompletedShared(raw, status));
            handle.update(|row| row.state = FileIOState::CompletedLocal(raw, status));
        }
        result
    }
}

/// The last handle reports a file to the backend that created it, even when
/// a different worker releases that handle.
pub trait BackendIOReporter: Send + Sync {
    fn closed(&self, bytes: u64);
    /// WAL traffic is reported once at its source regardless of the number
    /// of nested EXPLAIN observers.
    fn wal(&self, _usage: super::WALUsage) {}
}

pub use BackendIOReporter as TemporaryFileReporter;

/// A SQL backend and its database's slot table travel together when a statement dispatches work.
#[derive(Clone)]
pub struct BackendIO {
    pub(super) reporter: Option<std::sync::Weak<dyn BackendIOReporter>>,
    pub(super) timing: Option<Arc<std::sync::atomic::AtomicBool>>,
    registry: Arc<ActiveIORegistry>,
    pid: i32,
}

impl BackendIO {
    #[must_use]
    pub fn with_timing(mut self, setting: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.timing = Some(setting);
        self
    }

    #[must_use]
    pub fn with_temporary_files<T: TemporaryFileReporter + 'static>(self, owner: &Arc<T>) -> Self {
        self.with_reporter(owner)
    }

    #[must_use]
    pub fn with_reporter<T: BackendIOReporter + 'static>(mut self, owner: &Arc<T>) -> Self {
        self.reporter = Some(Arc::downgrade(owner) as std::sync::Weak<dyn BackendIOReporter>);
        self
    }

    pub(super) fn pid_for(&self, registry: &ActiveIORegistry) -> Option<i32> {
        std::ptr::eq(Arc::as_ptr(&self.registry), registry).then_some(self.pid)
    }
}

/// A positioned single-buffer transfer returns a byte count or the operating system's error number. Higher-level errors can leave the raw outcome unavailable.
pub fn transfer_result(result: &io::Result<usize>) -> Option<i32> {
    match result {
        Ok(bytes) => i32::try_from(*bytes).ok(),
        Err(error) => error.raw_os_error()?.checked_neg(),
    }
}

struct FileHandle<'a> {
    registry: &'a ActiveIORegistry,
    id: usize,
}

impl FileHandle<'_> {
    fn update(&self, operation: impl FnOnce(&mut ActiveFileIO)) {
        let mut slots = self.registry.slots.lock();
        let entry = &mut slots.entries[self.id];
        let Slot::Active { row, .. } = &mut entry.slot else {
            unreachable!("a live file handle owns its slot")
        };
        operation(row);
        entry.publish();
    }
}

impl Drop for FileHandle<'_> {
    fn drop(&mut self) {
        let mut slots = self.registry.slots.lock();
        let next = slots.first_idle;
        let entry = &mut slots.entries[self.id];
        let Slot::Active { row, .. } = &entry.slot else {
            unreachable!("a live file handle owns its slot")
        };
        entry.slot = Slot::Idle {
            generation: row.generation,
            next,
        };
        entry.publish();
        slots.first_idle = Some(self.id);
    }
}
