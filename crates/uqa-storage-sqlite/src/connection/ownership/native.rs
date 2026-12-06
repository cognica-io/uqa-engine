//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::path::Path;

use uqa_storage::{mvcc::DatabaseId, read_control::StorageReadControl};

use crate::{
    mvcc::leases::{LeaseNamespace, NativeLeaseAdmission, NativeLeaseFile},
    Result, SQLiteError,
};

pub(super) struct Admission {
    file: NativeLeaseFile,
    _held: NativeLeaseAdmission,
}

/// Every participating pool fences physical SQL transactions across a record-format conversion.
const COORDINATION_PROTOCOL: u64 = 3;
// A physical SQL transaction can refer to the pre-conversion layout until it ends.
const PHYSICAL_CATALOG: u64 = u64::MAX;

pub(super) struct Owner {
    _lease: Box<dyn Send + Sync>,
    file: NativeLeaseFile,
}

impl Owner {
    pub(super) fn retain_physical_catalog(
        &self,
        control: &StorageReadControl,
    ) -> Result<super::PhysicalCatalogLease> {
        let _admission = self.admit_catalog(control, true)?;
        Ok(super::PhysicalCatalogLease::Native {
            _held: self.file.retain_slot(PHYSICAL_CATALOG, (), control)?,
        })
    }

    pub(super) fn sole_owner_admission(
        &self,
        control: &StorageReadControl,
    ) -> Result<Option<Admission>> {
        let Some(held) = self.file.try_admit(control)? else {
            return Ok(None);
        };
        let mut owners = 0usize;
        self.file.visit(control, &mut |_| {
            owners += 1;
            Ok(())
        })?;
        Ok((owners == 1).then(|| Admission {
            file: self.file.clone(),
            _held: held,
        }))
    }

    pub(super) fn admit_records(&self, control: &StorageReadControl) -> Result<Admission> {
        self.admit_catalog(control, false)
    }

    fn admit_catalog(
        &self,
        control: &StorageReadControl,
        share_physical: bool,
    ) -> Result<Admission> {
        let held = self.file.admit(control)?;
        let mut compatible = true;
        let mut physical = false;
        self.file.visit(control, &mut |protocol| {
            physical |= protocol == PHYSICAL_CATALOG;
            compatible &= protocol == COORDINATION_PROTOCOL || protocol == PHYSICAL_CATALOG;
            Ok(())
        })?;
        if !compatible {
            return Err(SQLiteError::DatabaseCoordinationUpgradeBusy);
        }
        if physical && !share_physical {
            return Err(SQLiteError::DatabaseRestoreBusy);
        }
        Ok(Admission {
            file: self.file.clone(),
            _held: held,
        })
    }
}

impl Admission {
    pub(super) fn acquire(
        path: &Path,
        exclusive: bool,
        control: &StorageReadControl,
    ) -> Result<Self> {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(".uqa-owners");
        let file = NativeLeaseFile::open(
            Path::new(&sidecar),
            LeaseNamespace {
                magic: *b"UQAOWN01",
                // Physical path ownership spans every transaction-history incarnation.
                database: DatabaseId::from_bytes([0; 16]),
                incarnation: None,
            },
        )?;
        let held = file.admit(control)?;
        if exclusive {
            let mut occupied = false;
            file.visit(control, &mut |_| {
                occupied = true;
                Ok(())
            })?;
            if occupied {
                return Err(SQLiteError::DatabaseRestoreBusy);
            }
        }
        Ok(Self { file, _held: held })
    }

    pub(super) fn retain(&self, control: &StorageReadControl) -> Result<Owner> {
        Ok(Owner {
            _lease: self.file.retain(COORDINATION_PROTOCOL, control)?,
            file: self.file.clone(),
        })
    }
}
