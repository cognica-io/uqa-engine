//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A file slot is named by its database-wide SQL identifier. A process leases it across local reuse. Process death releases its kernel lock even when the last published operation never completed.

mod files;
mod record;
#[cfg(test)]
mod tests;

use cap_std::fs::Dir;
use parking_lot::Mutex;
use std::{fs::File, io, path::Path, sync::Arc};
use uqa_core::{
    io_usage::active::{ActiveFileIO, FileObservationError, PublishedFileSlot, SharedFileSlots},
    memory::{Produced, ProductionControl, ProductionVec},
};

pub(super) struct Table {
    database: Arc<Path>,
    directory: Mutex<Option<Arc<Dir>>>,
}

impl Table {
    pub(super) fn new(database: &Path) -> Self {
        Self {
            database: Arc::from(database),
            directory: Mutex::default(),
        }
    }

    fn directory(&self, create: bool) -> io::Result<Option<Arc<Dir>>> {
        let mut saved = self.directory.lock();
        if saved.is_none() {
            *saved = files::directory(&self.database, create)?.map(Arc::new);
        }
        Ok(saved.clone())
    }
}

/// The same open-file description retains ownership until the slot is retired. Explicit unlock also handles a fork that inherited the description before exec.
struct Owner(File);

impl Owner {
    fn claim(file: File) -> io::Result<Option<Self>> {
        Ok(files::try_lock(&file, false)?.then(|| Self(file)))
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

struct Slot {
    record: record::Writer,
    // Fields drop in order. Retire the writer before the kernel releases its slot to another process.
    _owner: Owner,
    id: usize,
}

impl PublishedFileSlot for Slot {
    fn id(&self) -> usize {
        self.id
    }
    fn first_generation(&self) -> u64 {
        self.record.first_generation()
    }
    fn publish(&mut self, row: &ActiveFileIO) -> io::Result<()> {
        self.record.publish(row)
    }
    fn clear(&mut self) -> io::Result<()> {
        self.record.clear()
    }
}

const MAX_ID: usize = i32::MAX as usize;
fn owner_name(id: usize) -> String {
    format!("{id}.owner")
}
fn record_name(id: usize) -> String {
    format!("{id}.slot")
}

impl SharedFileSlots for Table {
    fn allocate(&self) -> io::Result<Box<dyn PublishedFileSlot>> {
        let directory = self.directory(true)?.expect("created I/O slot directory");
        let gate = files::open(&directory, "registry", true)?;
        let _guard = files::Lock::exclusive(&gate)?;
        for id in 0..=MAX_ID {
            let Some(owner) = Owner::claim(files::open(&directory, &owner_name(id), true)?)? else {
                continue;
            };
            let data = files::open(&directory, &record_name(id), true)?;
            let record = record::Writer::claim(data, Arc::clone(&self.database))?;
            return Ok(Box::new(Slot {
                _owner: owner,
                record,
                id,
            }));
        }
        Err(io::Error::other("all database I/O identifiers are in use"))
    }

    fn snapshot(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<ActiveFileIO>>, FileObservationError> {
        let mut output = ProductionVec::new(*control);
        let Some(directory) = self.directory(false)? else {
            return Ok(output.finish()?);
        };
        // The first publisher can be creating the registry when a reader arrives.
        let gate = match files::open(&directory, "registry", false) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(output.finish()?),
            Err(error) => return Err(error.into()),
        };
        for id in 0..=MAX_ID {
            // A slot cannot be rebound between this liveness check and the record read. Other slots can be allocated between iterations.
            let _guard = files::Lock::read(&gate, control)?;
            let owner = match files::open(&directory, &owner_name(id), false) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(error) => return Err(error.into()),
            };
            if files::unowned(&owner)? {
                continue;
            }
            let file = files::open(&directory, &record_name(id), false)?;
            if let Some(row) = record::read(&file, &owner, &self.database, id, control)? {
                // The process may have exited between opening the owner and reading the slot.
                if !files::unowned(&owner)? {
                    output.push_produced(row)?;
                }
            }
        }
        Ok(output.finish()?)
    }
}
