//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical database owners exclude restoration across pools and retained resources.

use std::{path::Path, sync::Arc};

use uqa_core::memory::MemoryReservation;
use uqa_storage::{read_control::StorageReadControl, PersistentStorageIdentity};

use super::{Result, SQLiteError};

#[cfg(any(test, not(any(windows, all(unix, not(target_os = "emscripten"))))))]
mod local;

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod native;
#[cfg(test)]
mod tests;

#[cfg(not(any(windows, all(unix, not(target_os = "emscripten")))))]
use local::{Admission, Owner};
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
use native::{Admission, Owner};

pub(crate) struct DatabaseOwner {
    lease: Owner,
    memory: MemoryReservation,
}

/// Keeps the physical catalog generation live until the transaction or read completes.
pub(super) enum PhysicalCatalogLease {
    Local {
        _held: Arc<()>,
    },
    #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
    Native {
        _held: crate::mvcc::leases::NativeLease<()>,
    },
}

pub(super) struct RestoreAdmission(Admission);

/// Holds physical admission through initialization or conversion of an owned file.
pub(crate) struct DatabaseAdmission {
    _admission: Box<dyn Send + Sync>,
}

fn share(active: &mut std::sync::Weak<()>) -> Arc<()> {
    active.upgrade().unwrap_or_else(|| {
        let guard = Arc::new(());
        *active = Arc::downgrade(&guard);
        guard
    })
}

#[derive(Default)]
pub(super) struct MemoryCatalogAdmission {
    physical: std::sync::Weak<()>,
    conversion: std::sync::Weak<()>,
}

impl MemoryCatalogAdmission {
    fn enter_physical(&mut self) -> Result<Arc<()>> {
        if self.conversion.strong_count() != 0 {
            return Err(SQLiteError::DatabaseRestoreBusy);
        }
        Ok(share(&mut self.physical))
    }

    fn enter_conversion(&mut self) -> Result<Arc<()>> {
        if self.physical.strong_count() != 0 || self.conversion.strong_count() != 0 {
            return Err(SQLiteError::DatabaseRestoreBusy);
        }
        Ok(share(&mut self.conversion))
    }
}

impl DatabaseOwner {
    /// Keep new parent pools out while an existing auxiliary file changes its key.
    #[cfg(not(target_os = "emscripten"))]
    pub(super) fn sole_owner_admission(
        &self,
        control: &StorageReadControl,
    ) -> Result<Option<DatabaseAdmission>> {
        Ok(self
            .lease
            .sole_owner_admission(control)?
            .map(|admission| DatabaseAdmission {
                _admission: Box::new(admission),
            }))
    }
}

impl super::ManagedConnection {
    /// A transaction charges the database owner's allowance. A scoped read charges its caller.
    pub(super) fn retain_physical_catalog(
        &self,
        request: Option<&StorageReadControl>,
    ) -> Result<PhysicalCatalogLease> {
        let cancellation = request.map_or(
            &self.session.write_cancellation,
            StorageReadControl::cancellation,
        );
        cancellation
            .check()
            .map_err(uqa_storage::StorageBackendError::from)?;
        match &self.pool.owner {
            Some(owner) => {
                let transaction_control;
                let control = match request {
                    Some(control) => control,
                    None => {
                        transaction_control =
                            StorageReadControl::new(owner.memory.budget(), cancellation);
                        &transaction_control
                    }
                };
                owner.lease.retain_physical_catalog(control)
            }
            None => Ok(PhysicalCatalogLease::Local {
                _held: self.pool.memory_catalog.lock().enter_physical()?,
            }),
        }
    }

    pub(crate) fn admit_record_initialization(
        &self,
        control: &StorageReadControl,
    ) -> Result<DatabaseAdmission> {
        control.check()?;
        let admission: Box<dyn Send + Sync> = match &self.pool.owner {
            Some(owner) => Box::new(owner.lease.admit_records(control)?),
            None => Box::new(self.pool.memory_catalog.lock().enter_conversion()?),
        };
        Ok(DatabaseAdmission {
            _admission: admission,
        })
    }
}

fn admission(path: &Path, exclusive: bool, control: &StorageReadControl) -> Result<Admission> {
    control.check()?;
    let PersistentStorageIdentity::File(path) = PersistentStorageIdentity::for_database_path(path)?
    else {
        unreachable!("database file identity")
    };
    Admission::acquire(&path, exclusive, control)
}

fn retain(admission: &Admission, control: &StorageReadControl) -> Result<Arc<DatabaseOwner>> {
    let memory = control
        .memory()
        .reserve(std::mem::size_of::<DatabaseOwner>() + 2 * std::mem::size_of::<usize>())?;
    let lease = admission.retain(control)?;
    Ok(Arc::new(DatabaseOwner { lease, memory }))
}

pub(super) fn open(path: &Path, control: &StorageReadControl) -> Result<Arc<DatabaseOwner>> {
    retain(&admission(path, false, control)?, control)
}

/// Serialize selection and publication of a new encrypted file's salt across processes.
pub(super) fn admit_file_header(
    path: &Path,
    control: &StorageReadControl,
) -> Result<Option<DatabaseAdmission>> {
    let held = admission(path, false, control)?;
    match path.metadata() {
        Ok(metadata) if metadata.len() > 0 => Ok(None),
        Ok(_) => Ok(Some(DatabaseAdmission {
            _admission: Box::new(held),
        })),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Some(DatabaseAdmission {
            _admission: Box::new(held),
        })),
        Err(error) => Err(error.into()),
    }
}

impl RestoreAdmission {
    pub(super) fn acquire(path: &Path, control: &StorageReadControl) -> Result<Self> {
        if !path.metadata()?.is_file() {
            return Err(SQLiteError::StorageBackend(
                "database restoration requires an existing file".into(),
            ));
        }
        Ok(Self(admission(path, true, control)?))
    }

    /// Install the returned pool's ordinary lease before opening restore admission to another owner.
    pub(super) fn retain(&self, control: &StorageReadControl) -> Result<Arc<DatabaseOwner>> {
        retain(&self.0, control)
    }
}
