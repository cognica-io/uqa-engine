//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A heap replacement changes tuple addresses. Only creation and truncation start a new set of logical rows.

use uqa_storage::{CatalogFacade, StorageBackendError, StorageBackendResult};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(test, derive(serde::Serialize))]
pub(crate) struct TableGeneration {
    pub(crate) physical: [u8; 16],
    pub(crate) rows: [u8; 16],
}

#[derive(Clone, Copy)]
pub(crate) enum HeapReplacement {
    Rewrite,
    Truncate { restart_identity: bool },
}

impl TableGeneration {
    pub(crate) fn new(physical: [u8; 16]) -> Self {
        Self {
            physical,
            rows: physical,
        }
    }

    // The key follows a rename and cannot be inherited by a table that reuses the name.
    pub(crate) fn key(object: [u8; 16]) -> String {
        format!("__uqa_row_generation_{:032x}", u128::from_be_bytes(object))
    }

    pub(crate) fn from_catalog(
        physical: [u8; 16],
        value: Option<&str>,
    ) -> StorageBackendResult<Self> {
        let Some(value) = value else {
            return Ok(Self::new(physical));
        };
        let rows = u128::from_str_radix(value, 16)
            .ok()
            .filter(|id| *id != 0 && value.len() == 32)
            .ok_or_else(|| StorageBackendError::Other("invalid table row generation".into()))?;
        Ok(Self {
            physical,
            rows: rows.to_be_bytes(),
        })
    }

    pub(crate) fn replace(
        self,
        catalog: Option<&dyn CatalogFacade>,
        object: [u8; 16],
        change: HeapReplacement,
    ) -> StorageBackendResult<Self> {
        let physical = crate::new_table_storage_generation()?;
        match change {
            HeapReplacement::Rewrite => {
                if let Some(catalog) = catalog {
                    if self.rows == self.physical {
                        catalog.set_metadata(
                            &Self::key(object),
                            &format!("{:032x}", u128::from_be_bytes(self.rows)),
                        )?;
                    }
                }
                Ok(Self {
                    physical,
                    rows: self.rows,
                })
            }
            HeapReplacement::Truncate { .. } => {
                self.retire(catalog, object)?;
                Ok(Self::new(physical))
            }
        }
    }

    pub(crate) fn retire(
        self,
        catalog: Option<&dyn CatalogFacade>,
        object: [u8; 16],
    ) -> StorageBackendResult<()> {
        if self.rows != self.physical {
            if let Some(catalog) = catalog {
                catalog.delete_metadata(&Self::key(object))?;
            }
        }
        Ok(())
    }
}
