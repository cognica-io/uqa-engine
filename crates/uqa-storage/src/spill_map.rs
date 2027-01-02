//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordered immutable roots move from charged memory to encrypted temporary pages.

mod builder;
mod disk;
mod scratch;
#[cfg(test)]
mod tests;
mod workspace;

pub(crate) use builder::Builder;
pub(crate) use disk::RecordBytes;
pub(crate) use scratch::Scratch;

use std::{ops::Deref, sync::Arc};
use uqa_core::memory::{Budgeted, BudgetedSharedMap, MemoryBudget, MemoryError, MemoryReservation};

use crate::{read_control::StorageReadControl, StorageBackendError, StorageBackendResult};

pub(crate) trait Record: Sized + Send + Sync {
    fn memory_bytes(&self) -> StorageBackendResult<usize>;
    fn encoded_bytes(&self) -> StorageBackendResult<usize>;
    fn encode(&self, bytes: &mut Vec<u8>);
    fn decode(bytes: &[u8]) -> StorageBackendResult<Self>;
    fn encode_from(
        &self,
        bytes: &mut Vec<u8>,
        work: &mut (impl crate::image_io::work::Work + Send),
    ) -> impl std::future::Future<Output = StorageBackendResult<()>> + Send {
        async {
            work.checkpoint().await?;
            self.encode(bytes);
            Ok(())
        }
    }
}

pub(crate) enum Read<'a, V> {
    Borrowed(&'a V),
    Owned(Budgeted<V>),
}

/// Immutable resident values and authenticated spilled extents share the same selected root.
pub(crate) enum RecordRead<'a, V> {
    Resident(&'a V),
    Spilled(RecordBytes<'a>),
}

impl<V> Deref for Read<'_, V> {
    type Target = V;
    fn deref(&self) -> &V {
        match self {
            Self::Borrowed(value) => value,
            Self::Owned(value) => value,
        }
    }
}

enum Root<V> {
    // Sum the reachable payload leases independently of which session paid for them.
    Memory(BudgetedSharedMap<u128, Arc<Budgeted<V>>>, usize),
    Disk(disk::Map),
}

impl<V> Clone for Root<V> {
    fn clone(&self) -> Self {
        match self {
            Self::Memory(map, bytes) => Self::Memory(map.clone(), *bytes),
            Self::Disk(map) => Self::Disk(map.clone()),
        }
    }
}

/// Payloads and resident tree paths share a component allowance under the original owner. Clones keep immutable roots; spilling one root never rewrites another root's records.
pub(crate) struct Map<V> {
    root: Root<V>,
    len: usize,
    memory: MemoryBudget,
    resident_bytes: usize,
    max_encoded_bytes: usize,
    workspace: Option<Arc<workspace::Workspace>>,
    file_budget: Option<crate::temporary_file::FileBudget>,
}

impl<V> Clone for Map<V> {
    fn clone(&self) -> Self {
        Self {
            root: self.root.clone(),
            len: self.len,
            memory: self.memory.clone(),
            resident_bytes: self.resident_bytes,
            max_encoded_bytes: self.max_encoded_bytes,
            workspace: self.workspace.clone(),
            file_budget: self.file_budget.clone(),
        }
    }
}

impl<V> std::fmt::Debug for Map<V> {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("SpillMap")
            .field("len", &self.len)
            .field("spilled", &matches!(self.root, Root::Disk(_)))
            .finish_non_exhaustive()
    }
}

impl<V: Record> Map<V> {
    /// Keep immutable records and page leases while selecting future allocation ownership in constant work. Unused conversion workspace belongs to the previous writer and is not reused by the destination.
    pub(crate) fn into_mutation_budget(
        mut self,
        memory: &MemoryBudget,
        resident_bytes: usize,
    ) -> Self {
        self.root = match self.root {
            Root::Memory(map, bytes) => {
                // Existing pages retain their owners. Count their space against
                // the component limit without charging those owners twice.
                let structure = map.snapshot().structural_bytes().unwrap_or(usize::MAX);
                let remaining = resident_bytes
                    .saturating_sub(structure)
                    .saturating_sub(bytes);
                Root::Memory(map.into_mutation_budget(&memory.child(remaining)), bytes)
            }
            Root::Disk(map) => Root::Disk(map),
        };
        self.memory = memory.clone();
        self.resident_bytes = resident_bytes;
        self.workspace = None;
        self
    }

    pub(crate) fn new(memory: &MemoryBudget, resident_bytes: usize) -> Self {
        Self {
            root: Root::Memory(BudgetedSharedMap::new(&memory.child(resident_bytes)), 0),
            len: 0,
            memory: memory.clone(),
            resident_bytes,
            max_encoded_bytes: 0,
            workspace: None,
            file_budget: None,
        }
    }

    pub(crate) fn with_file_budget(
        memory: &MemoryBudget,
        resident_bytes: usize,
        budget: &crate::temporary_file::FileBudget,
    ) -> Self {
        Self {
            file_budget: Some(budget.clone()),
            ..Self::new(memory, resident_bytes)
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(crate) fn clear(&mut self) {
        *self = Self {
            file_budget: self.file_budget.clone(),
            ..Self::new(&self.memory, self.resident_bytes)
        };
    }

    pub(crate) fn iter(&self) -> Iter<'_, V> {
        self.iter_with_memory(&self.memory)
    }

    pub(crate) fn iter_with_memory<'a>(&'a self, memory: &'a MemoryBudget) -> Iter<'a, V> {
        Iter {
            map: self,
            memory,
            after: None,
            done: false,
        }
    }

    pub(crate) fn contains_key(&self, key: u128) -> StorageBackendResult<bool> {
        Ok(self.resident_charge(key)?.is_some())
    }

    /// An absent key has no entry. A spilled key has no resident payload.
    fn resident_charge(&self, key: u128) -> StorageBackendResult<Option<usize>> {
        match &self.root {
            Root::Memory(map, _) => Ok(map.get(&key).map(|value| value.reserved_bytes())),
            Root::Disk(map) => Ok(map.contains_key(key)?.then_some(0)),
        }
    }

    pub(crate) fn get(&self, key: u128) -> StorageBackendResult<Option<Read<'_, V>>> {
        self.get_with_memory(key, &self.memory)
    }

    pub(crate) fn get_with_memory(
        &self,
        key: u128,
        memory: &MemoryBudget,
    ) -> StorageBackendResult<Option<Read<'_, V>>> {
        match &self.root {
            Root::Memory(map, _) => Ok(map.get(&key).map(|value| Read::Borrowed(&***value))),
            Root::Disk(map) => map.get(key, memory).map(|value| value.map(Read::Owned)),
        }
    }

    /// Borrow a selected record without decoding or copying its complete spilled payload.
    pub(crate) fn read_record(
        &self,
        key: u128,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<RecordRead<'_, V>>> {
        control.check()?;
        let record = match &self.root {
            Root::Memory(map, _) => map.get(&key).map(|value| RecordRead::Resident(&***value)),
            Root::Disk(map) => map.record(key)?.map(RecordRead::Spilled),
        };
        control.check()?;
        Ok(record)
    }

    pub(crate) fn next(
        &self,
        after: Option<u128>,
    ) -> StorageBackendResult<Option<(u128, Read<'_, V>)>> {
        self.next_with_memory(after, &self.memory)
    }

    pub(crate) fn next_with_memory(
        &self,
        after: Option<u128>,
        memory: &MemoryBudget,
    ) -> StorageBackendResult<Option<(u128, Read<'_, V>)>> {
        match &self.root {
            Root::Memory(map, _) => Ok(map
                .range_from(
                    after
                        .as_ref()
                        .map_or(std::ops::Bound::Unbounded, std::ops::Bound::Excluded),
                )
                .next()
                .map(|(key, value)| (*key, Read::Borrowed(&***value)))),
            Root::Disk(map) => map
                .next(after, memory)
                .map(|entry| entry.map(|(key, value)| (key, Read::Owned(value)))),
        }
    }

    /// Enumerate metadata without decoding a spilled payload.
    pub(crate) fn next_key(
        &self,
        after: Option<u128>,
        memory: &MemoryBudget,
    ) -> StorageBackendResult<Option<u128>> {
        match &self.root {
            Root::Memory(map, _) => Ok(map
                .range_from(
                    after
                        .as_ref()
                        .map_or(std::ops::Bound::Unbounded, std::ops::Bound::Excluded),
                )
                .next()
                .map(|(key, _)| *key)),
            Root::Disk(map) => map.next_key(after, memory),
        }
    }

    pub(crate) fn insert(
        &mut self,
        key: u128,
        value: V,
        control: Option<&StorageReadControl>,
    ) -> StorageBackendResult<()> {
        crate::image_io::work::inline(self.insert_from(key, value, control, &mut ()))
    }

    pub(crate) async fn insert_from(
        &mut self,
        key: u128,
        value: V,
        control: Option<&StorageReadControl>,
        work: &mut (impl crate::image_io::work::Work + Send),
    ) -> StorageBackendResult<()> {
        work.checkpoint().await?;
        check(control)?;
        let replaced = self.resident_charge(key)?;
        let present = replaced.is_some();
        let Some(value) = self.insert_resident(key, value, replaced.unwrap_or_default())? else {
            self.len += usize::from(!present);
            return Ok(());
        };
        self.spill_from(control, work).await?;
        self.insert_disk_from(key, &value, present, control, work)
            .await
    }

    /// Return ownership when the resident tree cannot admit the value. Both a
    /// live mutation and an unpublished ordered builder use the same allowance.
    fn insert_resident(
        &mut self,
        key: u128,
        value: V,
        replaced: usize,
    ) -> StorageBackendResult<Option<V>> {
        let encoded_bytes = self.max_encoded_bytes.max(value.encoded_bytes()?);
        let workspace = if matches!(self.root, Root::Memory(..)) {
            match self.reserve_spill_workspace(encoded_bytes) {
                Ok(workspace) => workspace,
                Err(StorageBackendError::Memory(MemoryError::Limit { .. })) => {
                    return Ok(Some(value));
                }
                Err(error) => return Err(error),
            }
        } else {
            return Ok(Some(value));
        };
        if let Root::Memory(map, payload) = &mut self.root {
            let bytes = value
                .memory_bytes()?
                .checked_add(size_of::<MemoryReservation>())
                .ok_or(MemoryError::SizeOverflow)?;
            let updated = (*payload - replaced)
                .checked_add(bytes)
                .ok_or(MemoryError::SizeOverflow)?;
            match map.budget().reserve(bytes) {
                Ok(memory) => {
                    let value = Arc::new(Budgeted::new(value, memory));
                    match map.try_insert(key, Arc::clone(&value)) {
                        Ok(()) => {
                            *payload = updated;
                            self.max_encoded_bytes = encoded_bytes;
                            self.retain_spill_workspace(workspace);
                            return Ok(None);
                        }
                        Err(MemoryError::Limit { .. }) => {
                            let value = match Arc::try_unwrap(value) {
                                Ok(value) => value.into_parts().0,
                                Err(_) => unreachable!("failed tree insertion retains no value"),
                            };
                            return Ok(Some(value));
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
                Err(MemoryError::Limit { .. }) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(Some(value))
    }

    /// Roots larger than conversion scratch retain their space across sibling
    /// growth. Smaller roots only need a transient admission check; retaining a
    /// larger workspace for each tiny map would defeat bounded component sizing.
    /// A mutated clone needs its own workspace for its independent future root.
    fn reserve_spill_workspace(
        &mut self,
        encoded_bytes: usize,
    ) -> StorageBackendResult<Option<MemoryReservation>> {
        let bytes = disk::Builder::workspace_bytes(&self.memory)
            .checked_add(encoded_bytes)
            .ok_or(MemoryError::SizeOverflow)?;
        if bytes > self.memory.limit() {
            return Ok(None);
        }
        if let Some(workspace) = self
            .workspace
            .as_ref()
            .filter(|owner| Arc::strong_count(owner) == 1)
        {
            workspace.ensure(bytes)?;
            Ok(None)
        } else {
            let bytes = bytes
                .checked_add(size_of::<workspace::Workspace>())
                .ok_or(MemoryError::SizeOverflow)?;
            Ok(Some(self.memory.reserve(bytes)?))
        }
    }

    fn retain_spill_workspace(&mut self, workspace: Option<MemoryReservation>) {
        if let (Some(workspace), Root::Memory(resident, _)) = (workspace, &self.root) {
            if resident.budget().used() >= workspace.bytes() {
                self.workspace = Some(workspace::Workspace::new(workspace));
            }
        }
    }

    async fn insert_disk_from(
        &mut self,
        key: u128,
        value: &V,
        present: bool,
        control: Option<&StorageReadControl>,
        work: &mut (impl crate::image_io::work::Work + Send),
    ) -> StorageBackendResult<()> {
        if let Root::Disk(map) = &mut self.root {
            let mut candidate = map.clone();
            candidate
                .insert_from(key, value, &self.memory, work)
                .await?;
            candidate
                .compact_from::<V>(&self.memory, control, work)
                .await?;
            check(control)?;
            *map = candidate;
            self.len += usize::from(!present);
            Ok(())
        } else {
            unreachable!("resident insertion either succeeded or moved to disk")
        }
    }

    pub(crate) fn remove(
        &mut self,
        key: u128,
        control: Option<&StorageReadControl>,
    ) -> StorageBackendResult<()> {
        check(control)?;
        let Some(removed) = self.resident_charge(key)? else {
            return Ok(());
        };
        let workspace = if matches!(self.root, Root::Memory(..)) {
            match self.reserve_spill_workspace(self.max_encoded_bytes) {
                Ok(workspace) => workspace,
                Err(StorageBackendError::Memory(MemoryError::Limit { .. })) => {
                    self.spill(control)?;
                    None
                }
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        if let Root::Memory(map, payload) = &mut self.root {
            match map.with_remove(&key) {
                Ok(candidate) => {
                    *map = candidate;
                    *payload -= removed;
                    self.len -= 1;
                    self.retain_spill_workspace(workspace);
                    return Ok(());
                }
                Err(MemoryError::Limit { .. }) => {
                    drop(workspace);
                    self.spill(control)?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        if let Root::Disk(map) = &mut self.root {
            let mut candidate = map.clone();
            candidate.remove(key, &self.memory)?;
            candidate.compact::<V>(&self.memory, control)?;
            check(control)?;
            *map = candidate;
            self.len -= 1;
        }
        Ok(())
    }

    pub(crate) fn last(&self) -> StorageBackendResult<Option<(u128, Read<'_, V>)>> {
        match &self.root {
            Root::Memory(map, _) => Ok(map
                .last_before(std::ops::Bound::Unbounded)
                .map(|(key, value)| (*key, Read::Borrowed(&***value)))),
            Root::Disk(map) => map
                .last(&self.memory)
                .map(|entry| entry.map(|(key, value)| (key, Read::Owned(value)))),
        }
    }

    pub(crate) fn spill(
        &mut self,
        control: Option<&StorageReadControl>,
    ) -> StorageBackendResult<()> {
        crate::image_io::work::inline(self.spill_from(control, &mut ()))
    }

    async fn spill_from(
        &mut self,
        control: Option<&StorageReadControl>,
        work: &mut (impl crate::image_io::work::Work + Send),
    ) -> StorageBackendResult<()> {
        let Root::Memory(resident, _) = &self.root else {
            return Ok(());
        };
        let mut disk = disk::Builder::with_workspace(
            &self.memory,
            self.workspace
                .as_ref()
                .filter(|owner| Arc::strong_count(owner) == 1),
            self.file_budget.as_ref(),
        )?;
        for (key, value) in resident {
            check(control)?;
            disk.push_from(*key, &***value, &self.memory, work).await?;
        }
        let root = disk.finish()?;
        check(control)?;
        self.root = Root::Disk(root);
        self.workspace = None;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn is_spilled(&self) -> bool {
        matches!(self.root, Root::Disk(_))
    }

    #[cfg(test)]
    pub(crate) fn written_bytes(&self) -> u64 {
        match &self.root {
            Root::Memory(..) => 0,
            Root::Disk(map) => map.written_bytes(),
        }
    }
}

pub(crate) struct Iter<'a, V> {
    map: &'a Map<V>,
    memory: &'a MemoryBudget,
    after: Option<u128>,
    done: bool,
}

impl<'a, V: Record> Iterator for Iter<'a, V> {
    type Item = StorageBackendResult<(u128, Read<'a, V>)>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match self.map.next_with_memory(self.after, self.memory) {
            Ok(Some((key, value))) => {
                self.after = Some(key);
                Some(Ok((key, value)))
            }
            Ok(None) => {
                self.done = true;
                None
            }
            Err(error) => {
                self.done = true;
                Some(Err(error))
            }
        }
    }
}

fn io(error: std::io::Error) -> StorageBackendError {
    StorageBackendError::backend("temporary ordered pages", error)
}

pub(crate) fn invalid(message: &'static str) -> StorageBackendError {
    StorageBackendError::Other(format!("invalid temporary ordered record: {message}"))
}

impl Record for u64 {
    fn memory_bytes(&self) -> StorageBackendResult<usize> {
        Ok(size_of::<Self>())
    }
    fn encoded_bytes(&self) -> StorageBackendResult<usize> {
        Ok(8)
    }
    fn encode(&self, bytes: &mut Vec<u8>) {
        bytes.extend_from_slice(&self.to_le_bytes());
    }
    fn decode(bytes: &[u8]) -> StorageBackendResult<Self> {
        Ok(Self::from_le_bytes(
            bytes.try_into().map_err(|_| invalid("integer width"))?,
        ))
    }
}

fn check(control: Option<&StorageReadControl>) -> StorageBackendResult<()> {
    if let Some(control) = control {
        control.check()?;
    }
    Ok(())
}
