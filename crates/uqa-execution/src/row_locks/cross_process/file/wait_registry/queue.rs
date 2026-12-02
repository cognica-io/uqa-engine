//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Apply the relation lock queue rules to the sessions attached to a database across processes.

use super::{registry_error, CoordinatorState, FileLockCoordinator, WaitRecord};
use crate::row_locks::cross_process::{relation_mode_claim, requested_relation};
use crate::row_locks::{RelationLockMode, RelationWaitQueues, WaitResolution};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;

fn queues_for(waits: &[WaitRecord]) -> RelationWaitQueues {
    let mut queues = RelationWaitQueues::default();
    for waiter in waits {
        if let Some((_, mode)) = requested_relation(waiter.claim.offset) {
            queues.register(waiter.generation, waiter.id.cast_unsigned(), mode, |_| {
                false
            });
        }
    }
    queues
}

fn held_conflicts(
    state: &CoordinatorState,
    session: u64,
    slot: u64,
    requested: RelationLockMode,
) -> bool {
    RelationLockMode::ALL.into_iter().any(|held| {
        held.conflicts_with(requested)
            && state
                .holders
                .get(&relation_mode_claim(slot, held, false).offset)
                .is_some_and(|holders| holders.contains(&session))
    })
}

fn write_order(connection: &Connection, order: &[u64]) -> Result<(), String> {
    let mut change = connection
        .prepare_cached(
            "UPDATE lock_waits SET queue_position=?1 WHERE id=?2 AND queue_position<>?1",
        )
        .map_err(registry_error)?;
    for (position, waiter) in (0_i64..).zip(order) {
        change
            .execute(params![position, waiter.cast_signed()])
            .map_err(registry_error)?;
    }
    Ok(())
}

impl FileLockCoordinator {
    fn relation_waits(
        &self,
        state: &CoordinatorState,
        generation: u64,
    ) -> Result<Vec<WaitRecord>, String> {
        self.live_waits(
            state,
            "SELECT * FROM lock_waits WHERE relation_generation=?1 ORDER BY queue_position,id",
            [generation.cast_signed()],
        )
    }

    /// The metadata byte excludes another admission or reorder while the new wait takes its position.
    pub(super) fn place_relation_wait(
        &self,
        state: &CoordinatorState,
        session: u64,
        id: i64,
        slot: u64,
        mode: RelationLockMode,
        generation: u64,
    ) -> Result<(), String> {
        let mut waits = self.relation_waits(state, generation)?;
        waits.retain(|w| w.id != id);
        let mut queues = queues_for(&waits);
        queues.register(generation, id.cast_unsigned(), mode, |wanted| {
            held_conflicts(state, session, slot, wanted)
        });
        write_order(
            state.relation_identities.connection(),
            queues.order(generation),
        )
    }

    pub(in crate::row_locks::cross_process::file) fn earlier_relation_waiter(
        &self,
        state: &CoordinatorState,
        session: u64,
        slot: u64,
        mode: RelationLockMode,
    ) -> Result<bool, String> {
        let generation = state.relation_identities.pinned_generation(slot);
        let connection = state.relation_identities.connection();
        // Most relations have no wait descriptors. An empty indexed lookup admits the request without locking the wait registry.
        if connection
            .prepare_cached("SELECT 1 FROM lock_waits WHERE relation_generation=?1 LIMIT 1")
            .map_err(registry_error)?
            .query_row([generation.cast_signed()], |_| Ok(()))
            .optional()
            .map_err(registry_error)?
            .is_none()
        {
            return Ok(false);
        }
        let _metadata = self.wait_metadata()?;
        let waits = self.relation_waits(state, generation)?;
        let queues = queues_for(&waits);
        let id = state
            .waits
            .get(&session)
            .map_or(0, |w| w.id.cast_unsigned());
        let blocked = queues
            .blockers(generation, id, mode, |wanted| {
                held_conflicts(state, session, slot, wanted)
            })
            .next()
            .is_some();
        Ok(blocked)
    }

    pub(in crate::row_locks::cross_process::file) fn native_blocking_sessions(
        &self,
        pid: u32,
        session: u64,
    ) -> Result<Vec<(u32, u64)>, String> {
        let mut state = self.state.lock();
        let _metadata = self.wait_metadata()?;
        let waits = self.live_waits(
            &state,
            "SELECT * FROM lock_waits WHERE (native_pid=?1 AND session=?2)
             OR (relation_generation>0 AND relation_generation=(
                SELECT relation_generation FROM lock_waits WHERE native_pid=?1 AND session=?2))
             ORDER BY queue_position,id",
            params![pid, session.cast_signed()],
        )?;
        let Some(w) = waits.iter().find(|w| (w.pid, w.session) == (pid, session)) else {
            return Ok(Vec::new());
        };
        let mut holders = self
            .lock_holders_in(&mut state, [(w.claim, w.generation)])?
            .pop()
            .expect("one requested claim");
        holders.retain(|owner| *owner != (pid, session));
        if let Some((_, mode)) = requested_relation(w.claim.offset) {
            let queues = queues_for(&waits);
            let identities: HashMap<_, _> = waits
                .iter()
                .map(|wait| (wait.id.cast_unsigned(), (wait.pid, wait.session)))
                .collect();
            holders.extend(
                queues
                    .blockers(w.generation, w.id.cast_unsigned(), mode, |_| false)
                    .map(|id| identities[&id]),
            );
        }
        Ok(holders)
    }

    pub(in crate::row_locks) fn resolve_native_wait(
        &self,
        session: u64,
    ) -> Result<WaitResolution, String> {
        let mut state = self.state.lock();
        let _metadata = self.wait_metadata()?;
        let waits = self.live_waits(
            &state,
            "SELECT * FROM lock_waits ORDER BY relation_generation,queue_position,id",
            [],
        )?;
        if waits.len() < 2 {
            return Ok(WaitResolution::Waiting);
        }
        // Only another waiter can continue a deadlock cycle. Its registry row ID identifies it uniquely among all active processes.
        let identities: HashMap<_, _> = waits
            .iter()
            .map(|w| ((w.pid, w.session), w.id.cast_unsigned()))
            .collect();
        let Some(&start) = identities.get(&(std::process::id(), session)) else {
            return Ok(WaitResolution::Waiting);
        };
        let holders =
            self.lock_holders_in(&mut state, waits.iter().map(|w| (w.claim, w.generation)))?;
        let mut hard = HashMap::<u64, Vec<u64>>::new();
        for (w, owners) in waits.iter().zip(holders) {
            let own = (w.pid, w.session);
            hard.insert(
                w.id.cast_unsigned(),
                owners
                    .iter()
                    .filter(|owner| **owner != own)
                    .filter_map(|owner| identities.get(owner).copied())
                    .collect(),
            );
        }
        let queues = queues_for(&waits);
        let Some(orders) =
            queues.resolve_orders(start, |id| hard.get(&id).cloned().unwrap_or_default())
        else {
            self.retire_wait(&mut state, session)?;
            return Ok(WaitResolution::Deadlock);
        };
        if orders.is_empty() {
            return Ok(WaitResolution::Waiting);
        }
        let transaction = state
            .relation_identities
            .connection()
            .unchecked_transaction()
            .map_err(registry_error)?;
        for order in orders.values() {
            write_order(&transaction, order)?;
        }
        transaction.commit().map_err(registry_error)?;
        Ok(WaitResolution::Reordered)
    }
}
