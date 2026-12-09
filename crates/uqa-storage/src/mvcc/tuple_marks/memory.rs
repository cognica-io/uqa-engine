//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL snapshots share physical tuple allocation and marks. An online backup pins both at its own cut.

use super::{
    DocumentIdNamespace, StorageBackendResult, StorageReadControl, TupleLocation, TupleMarkWrite,
    TupleRetirementCommand, TupleVersionMark, TupleVersionMarks, TupleVersionRecord, VersionError,
};
use crate::document_store::{identifiers::DocumentIdAllocator, TupleLocationCursor};
use crate::memory_capture::{CapturedMemoryValue, MemoryCaptureCell, MemoryCaptureSource};
use std::ops::Bound::{Excluded, Included};
use uqa_core::memory::{MemoryBudget, RetainedMap, RetainedMapSnapshot};

type Address = (DocumentIdNamespace, TupleLocation);

pub struct MemoryTupleVersions {
    marks: RetainedMap<Address, TupleVersionRecord>,
    ends: RetainedMap<DocumentIdNamespace, TupleLocation>,
}

impl Default for MemoryTupleVersions {
    fn default() -> Self {
        Self::new(&MemoryBudget::new(usize::MAX))
    }
}

impl MemoryTupleVersions {
    pub fn new(memory: &MemoryBudget) -> Self {
        Self {
            marks: RetainedMap::new(memory),
            ends: RetainedMap::new(memory),
        }
    }

    /// Greatest address reserved in this generation, including deleted and rolled-back row versions.
    pub fn allocation_end(&self, table: DocumentIdNamespace) -> Option<TupleLocation> {
        self.ends.get(&table).copied()
    }

    /// Reserve from the selected physical generation, including locations used by a rolled-back writer.
    pub fn allocate(&mut self, table: DocumentIdNamespace) -> StorageBackendResult<TupleLocation> {
        let allocator = DocumentIdAllocator::new(None, table.object, table.generation)?;
        let mut cursor =
            TupleLocationCursor::restored(table.generation, self.allocation_end(table));
        let location = allocator.allocate_tuple_location(&mut cursor, None)?;
        self.ends.insert(table, location, 0)?;
        Ok(location)
    }

    pub fn restore_allocation(
        &mut self,
        table: DocumentIdNamespace,
        last: Option<TupleLocation>,
    ) -> StorageBackendResult<()> {
        if let Some(last) = last.filter(|value| self.ends.get(&table).is_none_or(|end| end < value))
        {
            self.ends.insert(table, last, 0)?;
        }
        Ok(())
    }

    pub fn into_mutation_budget(self, memory: &MemoryBudget) -> Self {
        Self {
            marks: self.marks.into_mutation_budget(memory),
            ends: self.ends.into_mutation_budget(memory),
        }
    }

    fn insert(
        &mut self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        mark: TupleVersionRecord,
    ) -> StorageBackendResult<()> {
        self.marks.insert((table, location), mark, 0)?;
        Ok(())
    }

    pub fn image_input(
        mut self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        control: &StorageReadControl,
    ) -> StorageBackendResult<uqa_core::image_io::ImageDecoder<Self, crate::StorageBackendError>>
    {
        Ok(uqa_core::image_io::ImageDecoder::new(
            control.memory(),
            control.cancellation(),
            move |mut reader| async move {
                let mark = TupleVersionRecord::read_image(&mut reader.input()).await?;
                if self.ends.get(&table).is_none_or(|end| location > *end) {
                    return Err(crate::StorageBackendError::Other(
                        "tuple mark outside the captured table allocation".into(),
                    ));
                }
                if self.marks.get(&(table, location)).is_some() {
                    return Err(crate::StorageBackendError::Other(
                        "duplicate memory tuple mark".into(),
                    ));
                }
                self.insert(table, location, mark)?;
                Ok(self)
            },
        )?)
    }
}

pub struct CapturedTupleVersions {
    marks: CapturedMemoryValue<RetainedMapSnapshot<Address, TupleVersionRecord>>,
    ends: CapturedMemoryValue<RetainedMapSnapshot<DocumentIdNamespace, TupleLocation>>,
}

impl CapturedTupleVersions {
    pub fn allocation_end(
        &self,
        table: DocumentIdNamespace,
    ) -> StorageBackendResult<Option<TupleLocation>> {
        Ok(self.ends.get()?.get(&table).copied())
    }

    pub fn next(
        &self,
        table: DocumentIdNamespace,
        after: Option<TupleLocation>,
    ) -> StorageBackendResult<Option<(TupleLocation, TupleVersionMark)>> {
        Ok(self
            .next_record(table, after)?
            .map(|(address, record)| (address, record.mark)))
    }

    pub fn next_record(
        &self,
        table: DocumentIdNamespace,
        after: Option<TupleLocation>,
    ) -> StorageBackendResult<Option<(TupleLocation, TupleVersionRecord)>> {
        let first = (table, after.unwrap_or(TupleLocation::FIRST));
        let start = if after.is_some() {
            Excluded(&first)
        } else {
            Included(&first)
        };
        Ok(self
            .marks
            .get()?
            .first_from(start)
            .and_then(|(&(owner, location), &mark)| (owner == table).then_some((location, mark))))
    }
}

impl MemoryCaptureSource for MemoryTupleVersions {
    type Frozen = CapturedTupleVersions;

    fn freeze(&self, control: &StorageReadControl) -> StorageBackendResult<Self::Frozen> {
        control.check()?;
        Ok(CapturedTupleVersions {
            marks: CapturedMemoryValue::new(self.marks.capture(control.memory())?, control)?,
            ends: CapturedMemoryValue::new(self.ends.capture(control.memory())?, control)?,
        })
    }
}

impl TupleVersionMarks for MemoryCaptureCell<MemoryTupleVersions> {
    fn read_mark(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<TupleVersionMark>> {
        Ok(self
            .read_record(table, location, control)?
            .map(|record| record.mark))
    }

    fn read_record(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<TupleVersionRecord>> {
        Ok(self
            .read_with_control(control)?
            .marks
            .get(&(table, location))
            .copied())
    }

    fn compare_exchange_mark(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        expected: Option<TupleVersionMark>,
        replacement: TupleVersionMark,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        self.publish_mark(
            table,
            location,
            TupleMarkWrite::unbound(expected, replacement),
            None,
            control,
        )
    }

    fn publish_mark(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        write: TupleMarkWrite,
        _command: Option<&TupleRetirementCommand>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        let mut marks = self.write_with_control(control)?;
        let previous = marks.marks.get(&(table, location)).copied();
        let Some(replacement) = write
            .apply(previous)
            .map_err(VersionError::into_storage_error)?
        else {
            return Ok(false);
        };
        if previous != Some(replacement) {
            marks.insert(table, location, replacement)?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        memory_capture::MemoryCaptureRegistry,
        mvcc::{MultiXactStatus, TupleMarkChange, TupleXmax},
    };
    use std::num::NonZeroU32;

    #[test]
    fn mark_images_require_an_allocated_address_in_their_own_generation() {
        let control = StorageReadControl::with_limit(64 << 10);
        let table = DocumentIdNamespace {
            object: [7; 16],
            generation: [9; 16],
        };
        let other = DocumentIdNamespace {
            generation: [10; 16],
            ..table
        };
        let mark = TupleMarkChange::Lock(TupleXmax::single(
            NonZeroU32::MIN,
            MultiXactStatus::ForKeyShare,
        ))
        .apply(None);
        let bytes = mark.encode(&control).unwrap();
        let decode = |versions: MemoryTupleVersions, table, address| {
            versions
                .image_input(table, address, &control)
                .unwrap()
                .read(&mut &bytes[..])
        };
        let original = || {
            let mut versions = MemoryTupleVersions::new(control.memory());
            let first = versions.allocate(table).unwrap();
            assert_eq!(first, TupleLocation::FIRST);
            versions
        };
        let first = TupleLocation::FIRST;
        let versions = decode(original(), table, first).unwrap();
        let duplicate = decode(versions, table, first).err().unwrap();
        assert!(duplicate
            .to_string()
            .contains("duplicate memory tuple mark"));
        for (owner, location) in [(table, TupleLocation::new(0, 2).unwrap()), (other, first)] {
            let error = decode(original(), owner, location).err().unwrap();
            assert!(error
                .to_string()
                .contains("outside the captured table allocation"));
        }
    }

    #[test]
    fn online_backup_keeps_its_mark_generation_across_row_locks_and_retirement() {
        let control = StorageReadControl::with_limit(64 << 10);
        let registry = MemoryCaptureRegistry::new();
        let source = registry
            .cell(MemoryTupleVersions::new(control.memory()))
            .unwrap();
        let table = DocumentIdNamespace {
            object: [2; 16],
            generation: [3; 16],
        };
        let other = DocumentIdNamespace {
            generation: [4; 16],
            ..table
        };
        let first = TupleLocation::FIRST;
        let next = TupleLocation::new(1, 7).unwrap();
        let locker = TupleXmax::single(NonZeroU32::MIN, MultiXactStatus::ForShare);
        let group = TupleXmax::MultiXact(NonZeroU32::new(5).unwrap());
        let lock = TupleMarkChange::Lock(locker);
        source.change_mark(table, first, lock, &control).unwrap();
        let cut_control = StorageReadControl::with_limit(64 << 10);
        let cut = registry.capture(&cut_control).unwrap();
        let retired = source
            .change_mark(
                table,
                first,
                TupleMarkChange::Retire {
                    xmax: group,
                    command: 0,
                },
                &control,
            )
            .unwrap();
        source.change_mark(table, next, lock, &control).unwrap();
        source.change_mark(other, first, lock, &control).unwrap();
        let frozen = source.captured(&cut).unwrap();
        assert!(!source
            .compare_exchange_mark(
                table,
                first,
                Some(lock.apply(None)),
                lock.apply(None),
                &control
            )
            .unwrap());
        assert!(source
            .compare_exchange_mark(table, first, Some(retired), retired, &control)
            .unwrap());
        assert_eq!(
            frozen.next(table, None).unwrap(),
            Some((first, lock.apply(None)))
        );
        assert_eq!(frozen.next(table, Some(first)).unwrap(), None);
        assert_eq!(frozen.next(other, None).unwrap(), None);
        assert_eq!(
            source.read_mark(table, first, &control).unwrap(),
            Some(retired)
        );
        let child = registry.capture(&control).unwrap();
        let newer = source.captured(&child).unwrap();
        assert_eq!(newer.next(table, None).unwrap(), Some((first, retired)));
        assert_eq!(
            newer.next(table, Some(first)).unwrap(),
            Some((next, lock.apply(None)))
        );
        assert_eq!(newer.next(table, Some(next)).unwrap(), None);
        assert_eq!(
            newer.next(other, None).unwrap(),
            Some((first, lock.apply(None)))
        );
        cut_control.cancellation().cancel();
        assert!(frozen.next(table, None).is_err());
        assert!(newer.next(table, None).is_ok());
    }
}
