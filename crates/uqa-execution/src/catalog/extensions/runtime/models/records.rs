//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bridge the already validated invocation to the statement's borrowed
//! storage session. No provider borrow crosses a call into package code.

use super::{ModelControl, PageWriter, SectionKind};
use crate::storage_errors::storage_error;
use uqa_sql::SQLError;
use uqa_storage::{
    model_records::{
        MemoryModelRecords, ModelChange, ModelNamespace, ModelRead, ModelRecordKind, ModelSection,
        ModelStore, ModelWrite,
    },
    read_control::StorageReadControl,
};

pub enum RecordSource<'a> {
    Memory(&'a MemoryModelRecords),
    Persistent(&'a dyn ModelStore),
}

pub enum RecordTarget<'a> {
    Memory(&'a mut MemoryModelRecords),
    Persistent(&'a dyn ModelStore),
}

impl ModelControl {
    fn storage(&self) -> StorageReadControl {
        StorageReadControl::new(&self.memory, &self.cancellation)
    }
}

impl RecordSource<'_> {
    pub(crate) fn section(namespace: ModelNamespace, section: &super::Section) -> ModelSection {
        let kind = if section.kind == SectionKind::Counter {
            ModelRecordKind::Counter
        } else {
            ModelRecordKind::Data
        };
        ModelSection {
            namespace,
            section: section.id.0,
            kind,
        }
    }

    pub(crate) fn visit(
        &self,
        read: ModelRead<'_>,
        control: &StorageReadControl,
        mut receive: impl FnMut(&[u8], &[u8]) -> Result<bool, SQLError>,
    ) -> Result<(), SQLError> {
        let mut failure = None;
        let mut visit = |key: &[u8], value: &[u8]| match receive(key, value) {
            Ok(more) => Ok(more),
            Err(error) => {
                failure = Some(error);
                Ok(false)
            }
        };
        let result = match self {
            Self::Memory(data) => data.visit(read, control, &mut visit),
            Self::Persistent(store) => store.visit(read, control, &mut visit),
        };
        if let Some(error) = failure {
            return Err(error);
        }
        result.map_err(|error| storage_error("read model records", &error))
    }
}

impl PageWriter<'_> {
    /// Copy one bounded page from the selected source generation. The extra
    /// record is only an existence probe for the continuation.
    pub fn fill(
        &mut self,
        namespace: ModelNamespace,
        source: RecordSource<'_>,
    ) -> Result<(), SQLError> {
        let (start, end) = self.request.selection.bounds();
        let control = self.control.storage();
        let read = ModelRead {
            section: RecordSource::section(namespace, self.section),
            start,
            end,
            limit: self.request.maximum_rows.saturating_add(1),
        };
        source.visit(read, &control, |key, value| {
            self.push(key, value).map_err(Into::into)
        })
    }
}

/// The host receives a whole validated batch. Only the driver constructs
/// this value, after the last record has passed its package codec.
pub struct EvaluatedBatch<'a> {
    pub(super) edits: &'a [ModelChange<'a>],
    pub(super) control: &'a ModelControl,
}
impl EvaluatedBatch<'_> {
    pub fn edits(&self) -> &[ModelChange<'_>] {
        self.edits
    }
    pub fn stage(
        self,
        namespace: ModelNamespace,
        target: RecordTarget<'_>,
    ) -> Result<(), SQLError> {
        let control = self.control.storage();
        let write = ModelWrite::Stage(self.edits);
        match target {
            RecordTarget::Memory(candidate) => candidate.apply(namespace, write, &control),
            RecordTarget::Persistent(store) => store.apply(namespace, write, &control),
        }
        .map_err(|error| storage_error("stage model records", &error))
    }
}
