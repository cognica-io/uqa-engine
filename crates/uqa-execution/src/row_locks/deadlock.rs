//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Deadlock detection across row holders, relation holders and ordered relation requests.

use super::relation_queue::RelationWaitQueues;
use super::{lock_strengths_conflict, LockTable};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
struct WaitEdge {
    waiter: u64,
    blocker: u64,
    // A relation queue can change its order. A held lock can only be released by its owner.
    queued_on: Option<u64>,
}

type QueueOrders = HashMap<u64, Vec<u64>>;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum WaitResolution {
    Waiting,
    Reordered,
    Deadlock,
}

impl LockTable {
    fn wait_edges(&self, session: u64, orders: &QueueOrders) -> Vec<WaitEdge> {
        let mut edges = Vec::new();
        let mut add = |blocker, queued_on| {
            edges.push(WaitEdge {
                waiter: session,
                blocker,
                queued_on,
            });
        };
        for (key, strength) in self.waiting.get(&session).into_iter().flatten() {
            for grant in self.rows.get(key).into_iter().flatten() {
                if grant.session_id != session
                    && lock_strengths_conflict(grant.effective_strength(), *strength)
                {
                    add(grant.session_id, None);
                }
            }
        }
        for (&table, &mode) in self
            .waiting_relations
            .for_session(session)
            .into_iter()
            .flatten()
        {
            for grant in self.relations.get(&table).into_iter().flatten() {
                if grant.session_id != session && grant.conflicting_mode(mode).is_some() {
                    add(grant.session_id, None);
                }
            }
            let queue = orders
                .get(&table)
                .map_or_else(|| self.waiting_relations.order(table), Vec::as_slice);
            let position = queue
                .iter()
                .position(|waiter| *waiter == session)
                .expect("registered relation waiter");
            for blocker in self
                .waiting_relations
                .conflicts_in(table, mode, &queue[..position])
            {
                add(blocker, Some(table));
            }
        }
        edges
    }

    pub(super) fn blocking_sessions(&self, session: u64) -> impl Iterator<Item = u64> {
        self.wait_edges(session, &QueueOrders::new())
            .into_iter()
            .map(|edge| edge.blocker)
    }

    /// Return the reversible queue edges on a cycle through this session. A cycle containing only holders has no such edges.
    fn cycle(&self, start: u64, orders: &QueueOrders) -> Option<Vec<WaitEdge>> {
        let mut reached = HashMap::new();
        let mut pending = vec![start];
        while let Some(session) = pending.pop() {
            for mut edge in self.wait_edges(session, orders) {
                if edge.blocker == start {
                    let mut queue_edges = Vec::new();
                    loop {
                        if edge.queued_on.is_some() {
                            queue_edges.push(edge);
                        }
                        if edge.waiter == start {
                            return Some(queue_edges);
                        }
                        edge = reached[&edge.waiter];
                    }
                }
                if let std::collections::hash_map::Entry::Vacant(previous) =
                    reached.entry(edge.blocker)
                {
                    previous.insert(edge);
                    pending.push(edge.blocker);
                }
            }
        }
        None
    }

    pub(super) fn resolve_wait(&mut self, start: u64) -> WaitResolution {
        let mut constraints = Vec::new();
        let mut alternatives = Vec::new();
        loop {
            let mut next = Vec::new();
            if let Some(orders) = self.waiting_relations.ordered_queues(&constraints) {
                // A proposed order must also leave both endpoints of every changed edge free of a cycle.
                let affected = constraints
                    .iter()
                    .flat_map(|edge| [edge.waiter, edge.blocker]);
                let mut cycle = None;
                for session in affected.chain(std::iter::once(start)) {
                    if let Some(edges) = self.cycle(session, &orders) {
                        let hard = edges.is_empty();
                        cycle = Some(edges);
                        if hard {
                            break;
                        }
                    }
                }
                match cycle {
                    Some(edges) => next = edges,
                    None if orders.is_empty() => return WaitResolution::Waiting,
                    None => {
                        for (table, order) in orders {
                            self.waiting_relations.replace_order(table, order);
                        }
                        return WaitResolution::Reordered;
                    }
                }
            }
            alternatives.push(next.into_iter());
            loop {
                let Some(options) = alternatives.last_mut() else {
                    return WaitResolution::Deadlock;
                };
                if let Some(edge) = options.next() {
                    constraints.push(edge);
                    break;
                }
                alternatives.pop();
                constraints.pop();
            }
        }
    }
}

impl RelationWaitQueues {
    /// Order only the affected queues. Fill each queue backwards so unconstrained sessions retain their relative priority.
    fn ordered_queues(&self, constraints: &[WaitEdge]) -> Option<QueueOrders> {
        let mut by_table = HashMap::<u64, Vec<&WaitEdge>>::new();
        for edge in constraints {
            by_table
                .entry(edge.queued_on.expect("queue ordering constraint"))
                .or_default()
                .push(edge);
        }
        let mut orders = QueueOrders::new();
        for (table, constraints) in by_table {
            let mut remaining = self.order(table).to_vec();
            let mut placed = HashSet::new();
            let mut order = Vec::with_capacity(remaining.len());
            while !remaining.is_empty() {
                let tail = remaining.iter().rposition(|session| {
                    constraints
                        .iter()
                        .all(|edge| edge.waiter != *session || placed.contains(&edge.blocker))
                })?;
                let next = remaining.remove(tail);
                placed.insert(next);
                order.push(next);
            }
            order.reverse();
            orders.insert(table, order);
        }
        Some(orders)
    }
}
