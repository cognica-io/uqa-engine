//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A provider's search index over the current transaction's private writes. Its roots share the command, savepoint and spill lifetimes of the writes they describe. These derived records never enter the commit.

use super::{
    CommittedRecordSnapshot, PreparedRecordWrite, PrivateRecordChanges, PrivateRecordSnapshot,
    VersionError, VersionResult,
};
use crate::read_control::StorageReadControl;
use std::sync::Arc;
use uqa_core::memory::{MemoryError, MemoryReservation};

/// Select canonical records and project their evaluated transitions into an unpublished index. The old presence is taken from the very same write condition, including for a previously deleted identity. A provider may decline to index a record and defer to its ordinary read path.
pub trait PrivateRecordIndexLayout: Send + Sync {
    fn selects(&self, key: &[u8]) -> bool;
    fn update(
        &self,
        records: &PrivateRecordChanges,
        write: &PreparedRecordWrite,
        previously_live: bool,
        control: &StorageReadControl,
    ) -> VersionResult<bool>;
}

pub(super) struct IndexRoot {
    records: PrivateRecordChanges,
    pub(super) view: PrivateRecordSnapshot,
    _memory: MemoryReservation,
}

#[derive(Clone, Default)]
pub(super) struct PrivateIndex {
    layout: Option<&'static dyn PrivateRecordIndexLayout>,
    pub(super) root: Option<Arc<IndexRoot>>,
}

impl PrivateIndex {
    pub(super) fn new(layout: Option<&'static dyn PrivateRecordIndexLayout>) -> Self {
        Self { layout, root: None }
    }

    pub(super) fn selects(&self, key: &[u8]) -> bool {
        self.layout.is_some_and(|layout| layout.selects(key))
    }

    pub(super) fn updated(
        &self,
        write: &PreparedRecordWrite,
        previously_live: bool,
        control: &StorageReadControl,
    ) -> VersionResult<Self> {
        let Some(layout) = self.layout.filter(|layout| layout.selects(write.key())) else {
            return Ok(self.clone());
        };
        let prepare = || {
            let records = self.root.as_ref().map_or_else(
                || PrivateRecordChanges::new(control.memory()),
                |root| root.records.fork(),
            );
            let memory = control
                .memory()
                .reserve(size_of::<IndexRoot>() + 2 * size_of::<usize>())?;
            if !layout.update(&records, write, previously_live, control)? {
                return Ok(None);
            }
            let view = records.snapshot()?;
            Ok(Some(Arc::new(IndexRoot {
                records,
                view,
                _memory: memory,
            })))
        };
        match prepare() {
            Ok(Some(root)) => Ok(Self {
                layout: self.layout,
                root: Some(root),
            }),
            // A secondary index that cannot fit must never certify a partial population. Keep the authoritative writes and their existing fallback.
            Ok(None) | Err(VersionError::Memory(MemoryError::Limit { .. })) => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    pub(super) fn rebuild(
        &self,
        writes: &PrivateRecordChanges,
        committed: &dyn CommittedRecordSnapshot,
        control: &StorageReadControl,
    ) -> VersionResult<Self> {
        let mut next = Self::new(self.layout);
        if next.layout.is_some() {
            let snapshot = writes.snapshot()?;
            let mut cursor = snapshot.cursor(&[], None, control)?;
            while let Some(entry) = cursor.next(control)? {
                if next.selects(entry.key()) {
                    let live = entry.metadata().revision.is_some()
                        && committed
                            .metadata(entry.key(), control)?
                            .is_some_and(|value| value.live);
                    next = next.updated(&entry.read(control)?, live, control)?;
                }
            }
        }
        Ok(next)
    }
}
