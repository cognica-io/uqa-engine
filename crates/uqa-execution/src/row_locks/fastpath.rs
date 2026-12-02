//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Per-backend relation lock slots and the strong-lock partitions that govern admission.

use super::RelationLockMode;
use std::collections::HashMap;
use uqa_sql::catalog::{index::system::SystemKey, VirtualRelation, DATABASE_OID};

const GROUPS: usize = 4;
const SLOTS_PER_GROUP: u8 = 16;

pub(crate) fn relation_database(oid: u32) -> i64 {
    let shared = oid < 16_384
        && (VirtualRelation::ALL
            .iter()
            .any(|r| r.oid() == i64::from(oid) && r.is_shared_catalog())
            || SystemKey::ALL
                .iter()
                .any(|i| i.index_oid == i64::from(oid) && i.relation.is_shared_catalog()));
    if shared {
        0
    } else {
        DATABASE_OID
    }
}

#[derive(Clone, Copy)]
pub(super) struct FastPathTag {
    group: usize,
    pub(super) partition: u16,
}

#[derive(Clone, Copy)]
pub(super) enum RelationPath {
    Internal,
    SharedTable,
    Local(FastPathTag),
}

impl RelationPath {
    pub(super) fn of(bytes: &[u8]) -> Self {
        let Some((uqa_sql::catalog::dependencies::RELATION_CLASS, oid)) =
            super::LockTarget::object_address(bytes)
        else {
            return Self::Internal;
        };
        let database = u32::try_from(relation_database(oid)).expect("database OID");
        if database == 0 {
            return Self::SharedTable;
        }
        // Native layout of SET_LOCKTAG_RELATION for the default lock method.
        let mut tag = [0; 16];
        tag[..4].copy_from_slice(&database.to_ne_bytes());
        tag[4..8].copy_from_slice(&oid.to_ne_bytes());
        tag[15] = 1;
        Self::Local(FastPathTag {
            group: ((u64::from(oid) * 49_157) as usize) & (GROUPS - 1),
            partition: (uqa_sql::expr::hash_bytes(&tag) & 1023) as u16,
        })
    }

    pub(super) fn local(self) -> Option<FastPathTag> {
        if let Self::Local(tag) = self {
            Some(tag)
        } else {
            None
        }
    }
}

#[derive(Default)]
pub(super) struct MemoryFastPath {
    pub(super) backends: HashMap<u64, BackendFastPath>,
    strong: HashMap<u16, usize>,
}

impl MemoryFastPath {
    pub(super) fn accepts(&self, session: u64, tag: FastPathTag) -> bool {
        !self.strong.contains_key(&tag.partition)
            && self
                .backends
                .get(&session)
                .is_none_or(|backend| backend.has_room(tag))
    }

    pub(super) fn add_strong(&mut self, partition: u16) {
        *self.strong.entry(partition).or_default() += 1;
    }

    pub(super) fn remove_strong(&mut self, partition: u16) {
        let count = self
            .strong
            .get_mut(&partition)
            .expect("registered strong relation lock");
        *count -= 1;
        if *count == 0 {
            self.strong.remove(&partition);
        }
    }
}

pub(super) struct StrongRequest<'a> {
    manager: &'a super::RowLockManager,
    partition: u16,
}

impl<'a> StrongRequest<'a> {
    pub(super) fn new(manager: &'a super::RowLockManager, tag: FastPathTag) -> Self {
        manager.state.lock().fast_path.add_strong(tag.partition);
        Self {
            manager,
            partition: tag.partition,
        }
    }
}

impl Drop for StrongRequest<'_> {
    fn drop(&mut self) {
        self.manager
            .state
            .lock()
            .fast_path
            .remove_strong(self.partition);
    }
}

impl super::LockTable {
    pub(super) fn release_fast_path(
        &mut self,
        session: u64,
        table: u64,
        grant: super::relation::MarkedRelationMode,
    ) {
        if let Some(partition) = grant.strong_partition {
            self.fast_path.remove_strong(partition);
        }
        if let Some(backend) = self.fast_path.backends.get_mut(&session) {
            let released = backend.release(table, grant.mode, |id| {
                Ok::<_, std::convert::Infallible>(self.relations.get(&id).is_some_and(|grants| {
                    grants.iter().any(|grant| {
                        grant.session_id == session
                            && grant.acquisitions.iter().any(|mode| mode.fastpath)
                    })
                }))
            });
            let Ok(()) = released;
            if backend.is_empty() {
                self.fast_path.backends.remove(&session);
            }
        }
    }
}

#[derive(Default)]
struct Group {
    // A transfer by another backend leaves this local count unchanged until release.
    used: u8,
    candidates: Vec<u64>,
}

#[derive(Default)]
pub(super) struct BackendFastPath {
    groups: [Group; GROUPS],
    // Transferred locks retain their original release path and refresh the group count.
    original: HashMap<u64, (usize, u8)>,
}

impl BackendFastPath {
    #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
    pub(super) fn originally_held(&self, id: u64) -> bool {
        self.original.contains_key(&id)
    }

    pub(super) fn has_room(&self, tag: FastPathTag) -> bool {
        self.groups[tag.group].used < SLOTS_PER_GROUP
    }

    pub(super) fn grant(
        &mut self,
        tag: FastPathTag,
        id: u64,
        mode: RelationLockMode,
        existing: bool,
    ) {
        let group = &mut self.groups[tag.group];
        if !existing {
            group.used += 1;
            if !group.candidates.contains(&id) {
                group.candidates.push(id);
            }
        }
        self.original.entry(id).or_insert((tag.group, 0)).1 |= 1 << mode as u8;
    }

    pub(super) fn release<E>(
        &mut self,
        id: u64,
        mode: RelationLockMode,
        mut holds_slot: impl FnMut(u64) -> Result<bool, E>,
    ) -> Result<(), E> {
        let Some(&(group, modes)) = self.original.get(&id) else {
            return Ok(());
        };
        let bit = 1 << mode as u8;
        if modes & bit == 0 {
            return Ok(());
        }
        let group_slots = &mut self.groups[group];
        let mut live = [false; SLOTS_PER_GROUP as usize];
        for (slot, &candidate) in group_slots.candidates.iter().enumerate() {
            live[slot] = holds_slot(candidate)?;
        }
        let mut slots = live.into_iter();
        group_slots
            .candidates
            .retain(|_| slots.next().expect("bounded fast-path group"));
        group_slots.used = group_slots.candidates.len() as u8;
        if modes == bit {
            self.original.remove(&id);
        } else {
            self.original.insert(id, (group, modes & !bit));
        }
        Ok(())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.original.is_empty()
    }
}

#[cfg(test)]
mod tests;
