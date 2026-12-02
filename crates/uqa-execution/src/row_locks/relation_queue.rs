//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation wait queues and the modes requested by each waiting session.

use super::{RelationLockGrant, RelationLockMode};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct RelationWaitQueues {
    by_session: HashMap<u64, HashMap<u64, RelationLockMode>>,
    by_relation: HashMap<u64, Vec<u64>>,
}

impl RelationWaitQueues {
    pub(super) fn for_session(&self, session: u64) -> Option<&HashMap<u64, RelationLockMode>> {
        self.by_session.get(&session)
    }

    pub(super) fn order(&self, table: u64) -> &[u64] {
        self.by_relation.get(&table).map_or(&[], Vec::as_slice)
    }

    pub(super) fn replace_order(&mut self, table: u64, order: Vec<u64>) {
        *self
            .by_relation
            .get_mut(&table)
            .expect("reordered wait queue") = order;
    }

    fn preceding(&self, table: u64, session: u64, held: Option<&RelationLockGrant>) -> &[u64] {
        let Some(queue) = self.by_relation.get(&table) else {
            return &[];
        };
        let position = queue
            .iter()
            .position(|waiter| *waiter == session)
            .or_else(|| {
                // A holder upgrading its lock goes ahead of the first waiter that already has to wait for it.
                let held = held?;
                queue.iter().position(|waiter| {
                    held.conflicting_mode(self.by_session[waiter][&table])
                        .is_some()
                })
            });
        &queue[..position.unwrap_or(queue.len())]
    }

    pub(super) fn blockers(
        &self,
        table: u64,
        session: u64,
        mode: RelationLockMode,
        held: Option<&RelationLockGrant>,
    ) -> impl Iterator<Item = u64> + '_ {
        self.conflicts_in(table, mode, self.preceding(table, session, held))
    }

    pub(super) fn conflicts_in<'a>(
        &'a self,
        table: u64,
        mode: RelationLockMode,
        preceding: &'a [u64],
    ) -> impl Iterator<Item = u64> + 'a {
        preceding
            .iter()
            .copied()
            .filter(move |waiter| mode.conflicts_with(self.by_session[waiter][&table]))
    }

    pub(super) fn register(
        &mut self,
        table: u64,
        session: u64,
        mode: RelationLockMode,
        held: Option<&RelationLockGrant>,
    ) {
        if let Some(existing) = self
            .by_session
            .get_mut(&session)
            .and_then(|tables| tables.get_mut(&table))
        {
            *existing = mode;
            return;
        }
        let position = self.preceding(table, session, held).len();
        self.by_relation
            .entry(table)
            .or_default()
            .insert(position, session);
        self.by_session
            .entry(session)
            .or_default()
            .insert(table, mode);
    }

    fn leave_queue(&mut self, table: u64, session: u64) {
        let queue = self
            .by_relation
            .get_mut(&table)
            .expect("a registered wait belongs to its relation queue");
        queue.retain(|waiter| *waiter != session);
        if queue.is_empty() {
            self.by_relation.remove(&table);
        }
    }

    pub(super) fn remove(&mut self, table: u64, session: u64) {
        let Some(tables) = self.by_session.get_mut(&session) else {
            return;
        };
        if tables.remove(&table).is_none() {
            return;
        }
        if tables.is_empty() {
            self.by_session.remove(&session);
        }
        self.leave_queue(table, session);
    }

    pub(super) fn remove_session(&mut self, session: u64) {
        if let Some(tables) = self.by_session.remove(&session) {
            for table in tables.into_keys() {
                self.leave_queue(table, session);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.by_relation.is_empty() && self.by_session.is_empty()
    }
}
