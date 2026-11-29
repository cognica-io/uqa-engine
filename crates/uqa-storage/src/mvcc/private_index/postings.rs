//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Document lists in a private record index share one ordered spill map. The high word identifies the list and the low word orders its live documents, including document zero. Removal unlinks the key from the current root. Retained copies keep the previous map.

use super::{StorageReadControl, VersionError, VersionResult};
use crate::spill_map::Map;
use uqa_core::DocId;

#[derive(Clone, Default)]
pub struct PrivatePostingLists {
    last: u64,
    live: Option<Map<u64>>,
}

impl PrivatePostingLists {
    /// Start a list in this root. Identifiers from an undone root belong to its own map.
    pub fn allocate(&mut self) -> VersionResult<u64> {
        self.last = self
            .last
            .checked_add(1)
            .ok_or(VersionError::InvalidEncoding(
                "private posting list space exhausted",
            ))?;
        Ok(self.last)
    }

    pub fn insert(
        &mut self,
        list: u64,
        id: DocId,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        let live = self.live.get_or_insert_with(|| {
            let memory = control.memory();
            let resident = memory.limit() / 16;
            control.file_budget().map_or_else(
                || Map::new(memory, resident),
                |files| Map::with_file_budget(memory, resident, files),
            )
        });
        live.insert((u128::from(list) << 64) | u128::from(id), 0, Some(control))?;
        Ok(())
    }

    pub fn remove(
        &mut self,
        list: u64,
        id: DocId,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        let live = self.live.as_mut().ok_or(VersionError::InvalidEncoding(
            "missing private posting list",
        ))?;
        live.remove((u128::from(list) << 64) | u128::from(id), Some(control))?;
        if live.is_empty() {
            self.live = None;
        }
        Ok(())
    }

    /// Seek the next live member of one list using the caller's read allowance.
    pub fn next(
        &self,
        list: u64,
        after: Option<DocId>,
        control: &StorageReadControl,
    ) -> VersionResult<Option<DocId>> {
        control.check()?;
        let Some(live) = &self.live else {
            return Ok(None);
        };
        let start = u128::from(list) << 64;
        let lower = after.map_or_else(|| start.checked_sub(1), |id| Some(start | u128::from(id)));
        let next = live.next_key(lower, control.memory())?;
        Ok(next
            .filter(|key| key >> 64 == u128::from(list))
            .map(|key| u64::try_from(key - start).expect("document in the selected list")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spilled_lists_keep_document_bounds_and_retained_roots_independent() {
        let control = StorageReadControl::with_limit(256 << 10);
        let mut lists = PrivatePostingLists::default();
        let first = lists.allocate().unwrap();
        let second = lists.allocate().unwrap();
        for id in [0, DocId::MAX] {
            lists.insert(first, id, &control).unwrap();
        }
        for id in 0..512 {
            lists.insert(second, id, &control).unwrap();
        }
        assert!(lists.live.as_ref().unwrap().is_spilled());
        let retained = lists.clone();
        lists.remove(first, 0, &control).unwrap();
        assert_eq!(lists.next(first, None, &control).unwrap(), Some(DocId::MAX));
        assert_eq!(lists.next(first, Some(DocId::MAX), &control).unwrap(), None);
        assert_eq!(lists.next(second, None, &control).unwrap(), Some(0));
        assert_eq!(retained.next(first, None, &control).unwrap(), Some(0));
        assert_eq!(
            retained.next(first, Some(0), &control).unwrap(),
            Some(DocId::MAX)
        );
        drop((lists, retained));
        assert_eq!(control.memory().used(), 0);
    }
}
