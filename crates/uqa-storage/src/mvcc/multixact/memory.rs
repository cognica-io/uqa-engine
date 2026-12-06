//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    allocated_id, MemberOrder, MultiXactMember, MultiXactMembers, MultiXactStore, RESERVE_ID,
};
use crate::{
    image_io::ImageReader,
    memory_capture::{MemoryCaptureCell, MemoryCaptureSource},
    mvcc::{SharedRecordValue, VersionError, VersionResult},
    read_control::StorageReadControl,
    StorageBackendError, StorageBackendResult,
};
use std::{io::Cursor, num::NonZeroU32, ops::Bound, sync::Arc};
use uqa_core::{
    image_io::ImageDecoder,
    memory::{Budgeted, BudgetedVec, MemoryBudget, MemoryError, RetainedMap, RetainedMapSnapshot},
};

struct Directory(RetainedMap<NonZeroU32, SharedRecordValue>);

impl Directory {
    fn install(&mut self, id: NonZeroU32, bytes: BudgetedVec<u8>) -> VersionResult<()> {
        if self.0.get(&id).is_some() {
            return Err(VersionError::InvalidEncoding("duplicate MultiXact ID"));
        }
        let footprint = bytes
            .capacity()
            .checked_add(size_of::<BudgetedVec<u8>>())
            .ok_or(MemoryError::SizeOverflow)?;
        let bytes = if bytes.budget().shares_allowance(self.0.budget()) {
            bytes
        } else {
            let reservation = self.0.budget().reserve(bytes.capacity())?;
            let (values, _original) = bytes.into_parts();
            BudgetedVec::from_parts(values, reservation)
        };
        self.0.insert(id, Arc::new(bytes), footprint)?;
        Ok(())
    }
}

type CapturedDirectory = Arc<Budgeted<RetainedMapSnapshot<NonZeroU32, SharedRecordValue>>>;

pub struct CapturedMultiXacts {
    groups: Option<CapturedDirectory>,
    control: StorageReadControl,
}

/// A detached reader keeps the original snapshot allowance while its bytes are reachable.
struct CapturedGroup {
    bytes: SharedRecordValue,
    _directory: CapturedDirectory,
}

impl AsRef<[u8]> for CapturedGroup {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl CapturedMultiXacts {
    pub fn next_image(
        &self,
        after: Option<NonZeroU32>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<(NonZeroU32, ImageReader<'static>)>> {
        self.control.check()?;
        control.check()?;
        let Some(groups) = &self.groups else {
            return Ok(None);
        };
        let Some((&id, bytes)) =
            groups.first_from(after.as_ref().map_or(Bound::Unbounded, Bound::Excluded))
        else {
            return Ok(None);
        };
        let group = CapturedGroup {
            bytes: bytes.clone(),
            _directory: groups.clone(),
        };
        let reader = ImageReader::new(Cursor::new(group), control)?
            .with_source_control(Some(&self.control), control)?;
        Ok(Some((id, reader)))
    }
}

impl MemoryCaptureSource for Directory {
    type Frozen = CapturedMultiXacts;

    fn freeze(&self, control: &StorageReadControl) -> StorageBackendResult<Self::Frozen> {
        control.check()?;
        let groups = (!self.0.is_empty())
            .then(|| self.0.capture(control.memory())?.into_shared())
            .transpose()?;
        Ok(CapturedMultiXacts {
            groups,
            control: control.clone(),
        })
    }
}

pub struct MemoryMultiXactStore(MemoryCaptureCell<Directory>);

impl MemoryMultiXactStore {
    pub fn new(memory: &MemoryBudget) -> Self {
        Self(MemoryCaptureCell::new(Directory(RetainedMap::new(memory))))
    }

    /// Select the group definitions and their physical tuple marks at one cut. Groups are immutable and every successful allocation publishes its definition.
    pub fn capture_with<T>(
        &self,
        control: &StorageReadControl,
        select: impl FnOnce() -> StorageBackendResult<T>,
    ) -> StorageBackendResult<(T, CapturedMultiXacts)> {
        let groups = self.0.read_with_control(control)?;
        let captured = groups.freeze(control)?;
        let selected = select()?;
        control.check()?;
        drop(groups);
        Ok((selected, captured))
    }

    /// Decode the ordered member stream directly into the immutable record. Install it only after reaching the validated end of the unit.
    pub fn image_input(
        self: &Arc<Self>,
        id: NonZeroU32,
        control: &StorageReadControl,
    ) -> StorageBackendResult<ImageDecoder<(), StorageBackendError>> {
        let destination = Arc::clone(self);
        let output_control = control.clone();
        Ok(ImageDecoder::new(
            control.memory(),
            control.cancellation(),
            move |mut reader| async move {
                let mut input = reader.input();
                let mut bytes = BudgetedVec::new(output_control.memory());
                let mut word = [0; MultiXactMember::WIDTH];
                let mut order = MemberOrder::default();
                while input.read(&mut word[..1]).await? != 0 {
                    input.exact(&mut word[1..]).await?;
                    let member =
                        MultiXactMember::decode(&word).map_err(VersionError::into_storage_error)?;
                    order
                        .accept(member)
                        .map_err(VersionError::into_storage_error)?;
                    bytes.extend_from_slice(&word)?;
                }
                order.finish().map_err(VersionError::into_storage_error)?;
                input.end().await?;
                destination
                    .0
                    .write_with_control(&output_control)?
                    .install(id, bytes)
                    .map_err(VersionError::into_storage_error)
            },
        )?)
    }
}

impl MultiXactStore for MemoryMultiXactStore {
    fn create_multi_xact(
        &self,
        members: &MultiXactMembers,
        control: &StorageReadControl,
    ) -> StorageBackendResult<NonZeroU32> {
        let bytes = members
            .encode(control)
            .map_err(VersionError::into_storage_error)?;
        let mut group = self.0.write_with_control(control)?;
        let last = group
            .0
            .last_before(Bound::Unbounded)
            .map(|(id, _)| u64::from(id.get()));
        let id = RESERVE_ID
            .prepare(last)
            .and_then(allocated_id)
            .map_err(VersionError::into_storage_error)?;
        group
            .install(id, bytes)
            .map_err(VersionError::into_storage_error)?;
        Ok(id)
    }

    fn multi_xact_members(
        &self,
        id: NonZeroU32,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<MultiXactMembers>> {
        let bytes = self.0.read_with_control(control)?.0.get(&id).cloned();
        bytes
            .map(|bytes| MultiXactMembers::decode(bytes.as_ref(), control))
            .transpose()
            .map_err(VersionError::into_storage_error)
    }
}
