//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The existing subset visitation and physical costing over admitted decisions.

use super::{
    decision::{Decision, Memo},
    JoinGraph, MAX_DP_RELATIONS,
};
use crate::cost_model::{CostEstimator, OperatorKind};
use crate::join_graph::MAX_JOIN_RELATIONS;
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    ValueRetentionError,
};

mod star;

pub(super) struct Search<'g, 'a> {
    graph: &'g JoinGraph,
    cost: &'g CostEstimator,
    decisions: Memo<'a, Decision>,
    control: ProductionControl<'a>,
    // Graph admission limits the relation domain to 64; these masks need no
    // heap allocation and visit neighbors in their original ascending order.
    neighbors: [u64; MAX_JOIN_RELATIONS],
}

impl<'g, 'a> Search<'g, 'a> {
    pub fn new(
        graph: &'g JoinGraph,
        cost: &'g CostEstimator,
        control: ProductionControl<'a>,
    ) -> Self {
        Self {
            graph,
            cost,
            decisions: Memo::new(control),
            control,
            neighbors: [0; MAX_JOIN_RELATIONS],
        }
    }

    pub fn optimize(mut self) -> Result<Option<Produced<super::JoinPlan>>, ValueRetentionError> {
        self.control.check()?;
        let n = self.graph.relation_count();
        if n == 0 {
            return Ok(None);
        }
        if n == 1 {
            return self
                .control
                .finish(
                    super::JoinPlan {
                        relations: 1,
                        cardinality: self.graph.cardinalities[0],
                        cost: self.graph.access_costs[0],
                        left: None,
                        right: None,
                        join_edge: None,
                        kind: None,
                    },
                    self.control.empty_reservation(),
                )
                .map(Some);
        }
        for crate::join_graph::Connection { edge, .. } in &self.graph.edges {
            self.control.check()?;
            self.neighbors[edge.left.trailing_zeros() as usize] |= edge.right;
            self.neighbors[edge.right.trailing_zeros() as usize] |= edge.left;
        }
        for index in 0..n {
            let leaf = Decision::leaf(
                index,
                self.graph.cardinalities[index],
                self.graph.access_costs[index],
            );
            self.decisions.insert(leaf.relations, leaf)?;
        }
        let mask = if n > MAX_DP_RELATIONS {
            self.greedy(n)?
        } else if self.star(n)? {
            self.graph.full_set()
        } else {
            self.enumerate(n)?;
            if self.decisions.get(self.graph.full_set()).is_some() {
                self.graph.full_set()
            } else {
                self.disconnected()?
            }
        };
        self.decisions.produce(mask).map(Some)
    }

    fn join(
        &self,
        left: Decision,
        right: Decision,
    ) -> Result<Option<Decision>, ValueRetentionError> {
        self.control.check()?;
        let mut edges = self.graph.connecting_edges(left.relations, right.relations);
        let Some(first) = edges.next() else {
            return Ok(None);
        };
        let kind = OperatorKind::HashJoinInner;
        let mut best = Decision {
            relations: left.relations | right.relations,
            cardinality: 0.0,
            cost: f64::INFINITY,
            left: left.relations,
            right: right.relations,
            edge: Some(first.edge),
            kind: Some(kind),
        };
        let mut cardinality = left.cardinality * right.cardinality;
        let mut selectivity = 1.0;
        let mut keys = 0;
        let mut unique = [false; 2];
        let mut outer_limit = None;
        for link in std::iter::once(first).chain(edges) {
            self.control.check()?;
            let edge = &link.edge;
            cardinality *= edge.selectivity;
            selectivity *= edge.selectivity;
            keys += 1;
            for (direction, (outer, inner)) in
                [(left, right), (right, left)].into_iter().enumerate()
            {
                if edge.lookup_column(inner.relations).is_none() {
                    continue;
                }
                unique[direction] = true;
                if let Some(indexed) = self.index_probe(link, outer, inner, best) {
                    best = indexed;
                    outer_limit = Some(outer.cardinality);
                }
            }
        }
        let work = if first.heap.is_some() {
            let (_, price) = crate::plan_cost::hash_alternative(
                [left.cardinality, right.cardinality],
                [unique[1], unique[0]],
                cardinality,
                selectivity,
                keys,
            );
            cardinality = price.rows;
            price.execution
        } else {
            self.cost
                .estimate_join(kind, left.cardinality, right.cardinality)
                .total()
        };
        let hash = work + left.cost + right.cost;
        if keys == 1 && first.heap.is_some() {
            if left.relations.is_power_of_two() && right.relations.is_power_of_two() {
                if let Some((endpoint, cost)) = first.heap.and_then(|heap| heap.merge) {
                    let inputs = [first.edge.left, first.edge.right];
                    if cost < best.cost {
                        best.cost = cost;
                        best.left = inputs[1 - endpoint];
                        best.right = inputs[endpoint];
                        best.edge = Some(first.edge);
                        best.kind = Some(OperatorKind::SortMergeJoin);
                        outer_limit = Some(1.0);
                    }
                }
            }
            if let Some(nested) = Self::nested_scan(
                left,
                right,
                first.edge,
                cardinality,
                selectivity,
                hash,
                best,
            ) {
                return Ok(Some(nested));
            }
        }
        if hash <= best.cost {
            best = Decision {
                relations: left.relations | right.relations,
                cardinality,
                cost: hash,
                left: left.relations,
                right: right.relations,
                edge: Some(first.edge),
                kind: Some(kind),
            };
        } else if let Some(limit) = outer_limit {
            best.cardinality = cardinality.min(limit);
        }
        Ok(Some(best))
    }

    fn index_probe(
        &self,
        link: &crate::join_graph::Connection,
        outer: Decision,
        inner: Decision,
        current: Decision,
    ) -> Option<Decision> {
        let work = if let Some(heap) = link.heap {
            let endpoint = usize::from(inner.relations == link.edge.right);
            let probe = heap.costs[endpoint]?;
            crate::plan_cost::probe_work(outer.cardinality, inner.cardinality, probe)
        } else {
            self.cost
                .estimate_join(
                    OperatorKind::IndexJoin,
                    outer.cardinality,
                    inner.cardinality,
                )
                .total()
        };
        let cost = outer.cost + work;
        (cost < current.cost).then_some(Decision {
            cost,
            left: outer.relations,
            right: inner.relations,
            edge: Some(link.edge),
            kind: Some(OperatorKind::IndexJoin),
            ..current
        })
    }

    fn nested_scan(
        left: Decision,
        right: Decision,
        edge: crate::join_graph::JoinEdge,
        cardinality: f64,
        selectivity: f64,
        hash: f64,
        best: Decision,
    ) -> Option<Decision> {
        for (outer, inner) in [(left, right), (right, left)] {
            if outer.cardinality > 1.0 || !inner.relations.is_power_of_two() {
                continue;
            }
            let single_match = edge.lookup_column(inner.relations).is_some();
            let cost = outer.cost
                + inner.cost
                + crate::plan_cost::nested_scan_work(
                    outer.cardinality,
                    inner.cardinality,
                    selectivity,
                    1,
                    single_match,
                );
            if crate::plan_cost::prefer_nested_scan(cost, hash, best.cost) {
                return Some(Decision {
                    cardinality,
                    cost,
                    left: outer.relations,
                    right: inner.relations,
                    kind: Some(OperatorKind::NestedLoopJoin),
                    ..best
                });
            }
        }
        None
    }

    fn enumerate(&mut self, n: usize) -> Result<(), ValueRetentionError> {
        let mut connected = Memo::new(self.control);
        let mut previous = ProductionVec::new(self.control);
        previous.reserve(n)?;
        for index in 0..n {
            let mask = 1_u64 << index;
            connected.insert(mask, ())?;
            previous.push_copy(mask)?;
        }
        for _size in 2..=n {
            let mut current = ProductionVec::new(self.control);
            for &mask in previous.iter() {
                self.control.check()?;
                let mut adjacent = 0;
                let mut nodes = mask;
                while nodes != 0 {
                    adjacent |= self.neighbors[nodes.trailing_zeros() as usize];
                    nodes &= nodes - 1;
                }
                let lowest = mask & mask.wrapping_neg();
                adjacent &= !(mask | (lowest - 1));
                while adjacent != 0 {
                    let next = adjacent & adjacent.wrapping_neg();
                    adjacent ^= next;
                    let combined = mask | next;
                    if connected.get(combined).is_none() {
                        connected.insert(combined, ())?;
                        current.push_copy(combined)?;
                    }
                }
            }
            for &mask in current.iter() {
                self.splits(mask, &connected)?;
            }
            previous = current;
        }
        Ok(())
    }

    fn splits(&mut self, mask: u64, connected: &Memo<'_, ()>) -> Result<(), ValueRetentionError> {
        let lowest = mask & mask.wrapping_neg();
        let rest = mask ^ lowest;
        let mut subset = rest.wrapping_sub(1) & rest;
        loop {
            self.control.check()?;
            let left_mask = subset | lowest;
            let right_mask = mask ^ left_mask;
            if connected.get(left_mask).is_some() && connected.get(right_mask).is_some() {
                if let (Some(left), Some(right)) = (
                    self.decisions.get(left_mask),
                    self.decisions.get(right_mask),
                ) {
                    if let Some(candidate) = self.join(left, right)? {
                        if self
                            .decisions
                            .get(mask)
                            .is_none_or(|existing| candidate.cost < existing.cost)
                        {
                            self.decisions.insert(mask, candidate)?;
                        }
                    }
                }
            }
            if subset == 0 {
                break;
            }
            subset = subset.wrapping_sub(1) & rest;
        }
        Ok(())
    }

    fn disconnected(&mut self) -> Result<u64, ValueRetentionError> {
        let mut remaining = self.graph.full_set();
        let mut plans = [Decision::EMPTY; MAX_JOIN_RELATIONS];
        let mut count = 0;
        while remaining != 0 {
            self.control.check()?;
            let start = remaining & remaining.wrapping_neg();
            let mut component = start;
            let mut pending = start;
            while pending != 0 {
                let node = pending.trailing_zeros() as usize;
                pending &= pending - 1;
                let new = self.neighbors[node] & remaining & !component;
                component |= new;
                pending |= new;
            }
            remaining &= !component;
            // Enumeration visits every connected subset in cardinality order,
            // so a component already has its settled optimal decision.
            plans[count] = self
                .decisions
                .get(component)
                .expect("connected component was enumerated");
            count += 1;
        }
        self.cross_components(&mut plans[..count])
    }

    fn cross_components(&mut self, plans: &mut [Decision]) -> Result<u64, ValueRetentionError> {
        // Stable insertion order matters for equal rows. At most 64 components
        // exist; insertion sort uses no hidden stable-sort allocation.
        for index in 1..plans.len() {
            let mut position = index;
            while position > 0
                && plans[position]
                    .cardinality
                    .total_cmp(&plans[position - 1].cardinality)
                    .is_lt()
            {
                plans.swap(position, position - 1);
                position -= 1;
            }
        }
        let mut result = plans[0];
        for &right in &plans[1..] {
            self.control.check()?;
            let cost = self
                .cost
                .estimate_join(
                    OperatorKind::CrossJoin,
                    result.cardinality,
                    right.cardinality,
                )
                .total()
                + result.cost
                + right.cost;
            result = Decision {
                relations: result.relations | right.relations,
                cardinality: result.cardinality * right.cardinality,
                cost,
                left: result.relations,
                right: right.relations,
                edge: None,
                kind: Some(OperatorKind::CrossJoin),
            };
            self.decisions.insert(result.relations, result)?;
        }
        Ok(result.relations)
    }

    fn greedy(&mut self, n: usize) -> Result<u64, ValueRetentionError> {
        let mut active = [Decision::EMPTY; MAX_JOIN_RELATIONS];
        for (index, item) in active[..n].iter_mut().enumerate() {
            *item = self
                .decisions
                .get(1_u64 << index)
                .expect("admitted base relation");
        }
        let mut count = n;
        while count > 1 {
            self.control.check()?;
            let mut best_cost = f64::INFINITY;
            let mut best = None;
            for left in 0..count {
                for right in left + 1..count {
                    if let Some(candidate) = self.join(active[left], active[right])? {
                        if candidate.cost < best_cost {
                            best_cost = candidate.cost;
                            best = Some((left, right, candidate));
                        }
                    }
                }
            }
            let Some((left, right, candidate)) = best else {
                return self.cross_components(&mut active[..count]);
            };
            self.decisions.insert(candidate.relations, candidate)?;
            active.copy_within(right + 1..count, right);
            count -= 1;
            active.copy_within(left + 1..count, left);
            active[count - 1] = candidate;
            active[..count].sort_unstable_by_key(|decision| decision.relations);
        }
        Ok(active[0].relations)
    }
}
