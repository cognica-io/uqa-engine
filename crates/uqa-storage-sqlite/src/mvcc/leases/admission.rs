//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Captures share the native admission byte until their leases are published. Restoration, rebinding and reclamation require that same byte exclusively. A second byte serializes slot allocation among capturing processes.

use super::{io_error, NativeLeaseFile, State};
use parking_lot::MutexGuard;
use std::{fs::File, time::Duration};
use uqa_storage::{
    mvcc::{VersionError, VersionResult},
    native_file::{lock_would_block, try_lock_byte, unlock_byte},
    read_control::StorageReadControl,
};

const ADMISSION: u64 = 0;
const PUBLICATION: u64 = 1;
const POLL: Duration = Duration::from_millis(1);

#[derive(Default)]
pub(super) enum LocalAdmission {
    #[default]
    Idle,
    Readers(usize),
    Exclusive,
}

pub(crate) struct NativeLeaseAdmission(NativeLeaseFile);

impl Drop for NativeLeaseAdmission {
    fn drop(&mut self) {
        self.0.release_admission();
    }
}

enum Capture {
    Admitted,
    Busy,
    InitializeNamespace,
}

struct SlotPublication<'a> {
    file: &'a File,
    _local: MutexGuard<'a, ()>,
}

impl Drop for SlotPublication<'_> {
    fn drop(&mut self) {
        let _ = unlock_byte(self.file, PUBLICATION);
    }
}

fn try_native(file: &File, offset: u64, exclusive: bool) -> VersionResult<bool> {
    match try_lock_byte(file, offset, exclusive) {
        Ok(()) => Ok(true),
        Err(error) if lock_would_block(&error) => Ok(false),
        Err(error) => Err(io_error(error)),
    }
}

impl State {
    fn try_publication(&self) -> VersionResult<Option<SlotPublication<'_>>> {
        let Some(local) = self.publication.try_lock() else {
            return Ok(None);
        };
        Ok(
            try_native(&self.file, PUBLICATION, true)?.then(|| SlotPublication {
                file: &self.file,
                _local: local,
            }),
        )
    }

    // Only exclusive admission can replace the namespace, even if a peer has begun a capture and has yet to publish its first lease.
    fn initialize_namespace(&self, control: &StorageReadControl) -> VersionResult<()> {
        let (namespace, count) = self.header()?;
        if namespace != self.namespace {
            let mut live = false;
            self.visit(count, control, &mut |_| {
                live = true;
                Ok(())
            })?;
            if live {
                return Err(VersionError::WrongDatabase);
            }
            self.publish_header(0)?;
        } else if self.file.metadata().map_err(io_error)?.len() == 0 {
            self.publish_header(0)?;
        }
        Ok(())
    }

    fn capture_namespace(&self) -> VersionResult<Capture> {
        let Some(_publication) = self.try_publication()? else {
            return Ok(Capture::Busy);
        };
        if self.file.metadata().map_err(io_error)?.len() == 0 || self.header()?.0 != self.namespace
        {
            Ok(Capture::InitializeNamespace)
        } else {
            Ok(Capture::Admitted)
        }
    }
}

impl NativeLeaseFile {
    pub(crate) fn admit(
        &self,
        control: &StorageReadControl,
    ) -> VersionResult<NativeLeaseAdmission> {
        self.acquire_admission(control)?;
        Ok(NativeLeaseAdmission(self.clone()))
    }

    pub(in crate::mvcc) fn acquire_admission(
        &self,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        while !self.try_exclusive(control)? {
            std::thread::sleep(POLL);
        }
        Ok(())
    }

    /// Optional maintenance yields to an existing admission, including a restoration in this process.
    pub(crate) fn try_admit(
        &self,
        control: &StorageReadControl,
    ) -> VersionResult<Option<NativeLeaseAdmission>> {
        Ok(self
            .try_exclusive(control)?
            .then(|| NativeLeaseAdmission(self.clone())))
    }

    fn try_exclusive(&self, control: &StorageReadControl) -> VersionResult<bool> {
        control.cancellation().check()?;
        let Some(mut local) = self.0.admitted.try_lock() else {
            return Ok(false);
        };
        if !matches!(*local, LocalAdmission::Idle) || !try_native(&self.0.file, ADMISSION, true)? {
            return Ok(false);
        }
        if let Err(error) = self.0.initialize_namespace(control) {
            unlock_byte(&self.0.file, ADMISSION).map_err(io_error)?;
            return Err(error);
        }
        *local = LocalAdmission::Exclusive;
        Ok(true)
    }

    pub(in crate::mvcc) fn acquire_capture(
        &self,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        loop {
            control.cancellation().check()?;
            match self.try_capture()? {
                Capture::Admitted => return Ok(()),
                Capture::Busy => std::thread::sleep(POLL),
                Capture::InitializeNamespace => drop(self.admit(control)?),
            }
        }
    }

    fn try_capture(&self) -> VersionResult<Capture> {
        let Some(mut local) = self.0.admitted.try_lock() else {
            return Ok(Capture::Busy);
        };
        match &mut *local {
            LocalAdmission::Readers(count) => {
                *count += 1;
                return Ok(Capture::Admitted);
            }
            LocalAdmission::Exclusive => return Ok(Capture::Busy),
            LocalAdmission::Idle => {}
        }
        if !try_native(&self.0.file, ADMISSION, false)? {
            return Ok(Capture::Busy);
        }
        let result = self.0.capture_namespace();
        if matches!(result, Ok(Capture::Admitted)) {
            *local = LocalAdmission::Readers(1);
        } else {
            unlock_byte(&self.0.file, ADMISSION).map_err(io_error)?;
        }
        result
    }

    pub(in crate::mvcc) fn release_admission(&self) {
        let mut local = self.0.admitted.lock();
        match &mut *local {
            LocalAdmission::Readers(count) if *count > 1 => *count -= 1,
            LocalAdmission::Exclusive | LocalAdmission::Readers(_) => {
                let _ = unlock_byte(&self.0.file, ADMISSION);
                *local = LocalAdmission::Idle;
            }
            LocalAdmission::Idle => unreachable!("a held native admission owns the byte"),
        }
    }

    pub(in crate::mvcc) fn retain_snapshot(
        &self,
        sequence: u64,
        control: &StorageReadControl,
    ) -> VersionResult<Box<dyn Send + Sync>> {
        loop {
            control.cancellation().check()?;
            if let Some(_publication) = self.0.try_publication()? {
                return self.retain(sequence, control);
            }
            std::thread::sleep(POLL);
        }
    }
}
