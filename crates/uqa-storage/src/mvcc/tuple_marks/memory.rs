//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL snapshots share physical tuple allocation and marks. An online backup pins both at its own cut.

use super::{
    DocumentIdNamespace, StorageBackendResult, StorageReadControl, TupleLocation, TupleMarkWrite,
    TupleRetirementCommand, TupleVersionMark, TupleVersionMarks, TupleVersionOrigin,
    TupleVersionRecord, VersionError,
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

    fn contains_location(&self, table: DocumentIdNamespace, location: TupleLocation) -> bool {
        self.allocation_end(table)
            .is_some_and(|end| location <= end)
    }

    /// Both physical headers and committed retirements must fit the table generation selected by the image.
    pub fn check_image_location(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
    ) -> StorageBackendResult<()> {
        if self.contains_location(table, location) {
            Ok(())
        } else {
            Err(crate::StorageBackendError::Other(
                "tuple location outside the captured table allocation".into(),
            ))
        }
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

    /// Reserve the physical directory entry before writing the document. Once its write succeeds, publishing the installed location cannot fail.
    pub fn prepare_installation(
        &mut self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        origin: TupleVersionOrigin,
        inherited: Option<super::TupleXmax>,
    ) -> StorageBackendResult<impl FnOnce() + '_> {
        if !self.contains_location(table, location) {
            return Err(
                VersionError::InvalidEncoding("tuple installation outside allocated heap")
                    .into_storage_error(),
            );
        }
        let key = (table, location);
        let previous = self.marks.get(&key).copied();
        let record = origin
            .install(previous, inherited)
            .map_err(VersionError::into_storage_error)?;
        let insertion = (previous != Some(record))
            .then(|| self.marks.prepare_insert(key, 0))
            .transpose()?;
        Ok(move || {
            if let Some(insertion) = insertion {
                insertion.publish(record);
            }
        })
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
                self.check_image_location(table, location)?;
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
        mut after: Option<TupleLocation>,
    ) -> StorageBackendResult<Option<(TupleLocation, TupleVersionMark)>> {
        while let Some((address, record)) = self.next_record(table, after)? {
            if let Some(mark) = record.mark() {
                return Ok(Some((address, mark)));
            }
            after = Some(address);
        }
        Ok(None)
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

impl super::TupleVersionDirectory for MemoryCaptureCell<MemoryTupleVersions> {
    fn install_record(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        origin: TupleVersionOrigin,
        inherited: Option<super::TupleXmax>,
        _command: Option<&super::TupleRetirementCommand>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<()> {
        self.write_with_control(control)?
            .prepare_installation(table, location, origin, inherited)?();
        Ok(())
    }

    fn prune_record(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        expected: TupleVersionRecord,
        action: super::HeapPrune,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        let mut versions = self.write_with_control(control)?;
        let key = (table, location);
        if versions.marks.get(&key) != Some(&expected) {
            return Ok(false);
        }
        match action {
            super::HeapPrune::MarkDead if expected != TupleVersionRecord::Dead => {
                versions.insert(table, location, TupleVersionRecord::Dead)?;
            }
            super::HeapPrune::Free => {
                versions.marks.remove(&key)?;
            }
            super::HeapPrune::MarkDead => {}
        }
        Ok(true)
    }

    fn scan_records(
        &self,
        table: DocumentIdNamespace,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Box<dyn super::TupleVersionScan>> {
        let snapshot = self.read_with_control(control)?.freeze(control)?;
        Ok(Box::new(MemoryTupleScan {
            snapshot,
            table,
            after: None,
            finished: false,
        }))
    }
}

struct MemoryTupleScan {
    snapshot: CapturedTupleVersions,
    table: DocumentIdNamespace,
    after: Option<TupleLocation>,
    finished: bool,
}

impl super::TupleVersionScan for MemoryTupleScan {
    fn visit_next(
        &mut self,
        limit: std::num::NonZeroUsize,
        control: &StorageReadControl,
        visit: &mut super::TupleVersionVisitor<'_>,
    ) -> StorageBackendResult<bool> {
        control.check()?;
        if std::mem::replace(&mut self.finished, true) {
            return Ok(false);
        }
        for _ in 0..limit.get() {
            let Some((location, record)) = self.snapshot.next_record(self.table, self.after)?
            else {
                return Ok(false);
            };
            let keep_scanning = visit(location, record)?;
            control.check()?;
            if !keep_scanning {
                return Ok(false);
            }
            self.after = Some(location);
        }
        self.finished = false;
        Ok(true)
    }
}

impl TupleVersionMarks for MemoryCaptureCell<MemoryTupleVersions> {
    fn installations(&self) -> Option<&dyn super::TupleVersionDirectory> {
        Some(self)
    }

    fn read_mark(
        &self,
        table: DocumentIdNamespace,
        location: TupleLocation,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<TupleVersionMark>> {
        Ok(self
            .read_record(table, location, control)?
            .and_then(TupleVersionRecord::mark))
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
    fn abandoning_a_prepared_installation_preserves_the_directory_and_allocation() {
        let control = StorageReadControl::with_limit(64 << 10);
        let mut versions = MemoryTupleVersions::new(control.memory());
        let table = DocumentIdNamespace {
            object: [1; 16],
            generation: [2; 16],
        };
        let origin = TupleVersionOrigin {
            document: u64::MAX,
            xmin: Some(3),
        };
        let location = versions.allocate(table).unwrap();
        drop(
            versions
                .prepare_installation(table, location, origin, None)
                .unwrap(),
        );
        assert_eq!(versions.allocation_end(table), Some(location));
        assert!(versions.marks.get(&(table, location)).is_none());
        versions
            .prepare_installation(table, location, origin, None)
            .unwrap()();
        let saved = versions.marks.get(&(table, location)).copied();
        assert_eq!(saved, Some(TupleVersionRecord::Installed(origin)));
        assert!(versions
            .prepare_installation(
                table,
                location,
                TupleVersionOrigin {
                    document: 42,
                    ..origin
                },
                None
            )
            .is_err());
        assert_eq!(versions.marks.get(&(table, location)).copied(), saved);

        let replacement = versions.allocate(table).unwrap();
        let locker = TupleXmax::single(NonZeroU32::MIN, MultiXactStatus::ForKeyShare);
        versions
            .prepare_installation(table, replacement, origin, Some(locker))
            .unwrap()();
        versions
            .prepare_installation(table, replacement, origin, None)
            .unwrap()();
        let carried = versions.marks.get(&(table, replacement)).copied().unwrap();
        assert_eq!(carried.origin(), Some(origin));
        assert_eq!(
            carried.mark(),
            Some(TupleMarkChange::Lock(locker).apply(None))
        );
    }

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
