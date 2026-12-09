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

enum Slot {
    Idle {
        generation: u64,
        next: Option<usize>,
    },
    Active(ActiveFileIO),
}

#[derive(Default)]
struct Slots {
    entries: Vec<Slot>,
    first_idle: Option<usize>,
}

#[derive(Default)]
pub struct ActiveIORegistry {
    slots: Mutex<Slots>,
}

impl ActiveIORegistry {
    pub fn backend(self: &Arc<Self>, pid: i32) -> BackendIO {
        BackendIO {
            registry: Arc::clone(self),
            pid,
        }
    }

    /// Copy each slot under its publication lock. Formatting, memory admission and cancellation run outside that lock.
    pub fn snapshot(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<ActiveFileIO>>, ValueRetentionError> {
        control.check()?;
        let count = self.slots.lock().entries.len();
        let mut rows = ProductionVec::new(*control);
        for index in 0..count {
            control.check_cancellation()?;
            let entry = match &self.slots.lock().entries[index] {
                Slot::Idle { .. } => continue,
                Slot::Active(row) => row.clone(),
            };
            rows.push_produced(control.finish(entry, control.empty_reservation())?)?;
        }
        rows.finish()
    }

    fn acquire(&self, pid: Option<i32>) -> FileHandle<'_> {
        let mut slots = self.slots.lock();
        let (id, generation) = match slots.first_idle {
            Some(id) => {
                let Slot::Idle { generation, next } = slots.entries[id] else {
                    unreachable!("free list contains a live file request")
                };
                slots.first_idle = next;
                (id, generation.wrapping_add(1))
            }
            None => (slots.entries.len(), 0),
        };
        let entry = Slot::Active(ActiveFileIO {
            pid,
            id,
            generation,
            state: FileIOState::HandedOut,
            transfer: None,
        });
        if id == slots.entries.len() {
            slots.entries.push(entry);
        } else {
            slots.entries[id] = entry;
        }
        FileHandle { registry: self, id }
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

/// A SQL backend and its database's slot table travel together when a statement dispatches work.
#[derive(Clone)]
pub struct BackendIO {
    registry: Arc<ActiveIORegistry>,
    pid: i32,
}

impl BackendIO {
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
        let Slot::Active(row) = &mut slots.entries[self.id] else {
            unreachable!("a live file handle owns its slot")
        };
        operation(row);
    }
}

impl Drop for FileHandle<'_> {
    fn drop(&mut self) {
        let mut slots = self.registry.slots.lock();
        let Slot::Active(row) = &slots.entries[self.id] else {
            unreachable!("a live file handle owns its slot")
        };
        slots.entries[self.id] = Slot::Idle {
            generation: row.generation,
            next: slots.first_idle,
        };
        slots.first_idle = Some(self.id);
    }
}
