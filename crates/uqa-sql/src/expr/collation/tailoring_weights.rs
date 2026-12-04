//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relative rules insert nodes between fixed UCA weights. Allocate their final weights after all insertions so a later reset can insert before an earlier relation.

use super::{
    elements::{CollationElement, CASE_MASK, QUATERNARY_MASK, TERTIARY_MASK},
    root_elements::RootElements,
    weight_allocation::WeightAllocation,
    ProductionControl, ProductionSmallVec, SQLError, Strength,
};
use uqa_core::memory::ProductionMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Weight {
    Fixed(u32),
    Node(usize),
}

const ZERO: Weight = Weight::Fixed(0);
const BEFORE_WEIGHT: u32 = 0x0100;

#[derive(Clone, Copy, Debug)]
pub(super) struct Element {
    pub weights: [Weight; 4],
    pub case: u16,
}

impl Element {
    pub fn from_base(ce: CollationElement) -> Self {
        let low = ce.non_primary();
        Self {
            weights: [
                Weight::Fixed(ce.primary()),
                Weight::Fixed(u32::from(ce.secondary())),
                Weight::Fixed(u32::from(low.tertiary_case_quarternary(TERTIARY_MASK))),
                Weight::Fixed(u32::from(
                    low.tertiary_case_quarternary(QUATERNARY_MASK) >> 6,
                )),
            ],
            case: low.tertiary_case_quarternary(CASE_MASK),
        }
    }

    pub fn strength(self) -> usize {
        self.weights
            .iter()
            .position(|weight| *weight != ZERO)
            .unwrap_or(4)
    }
}

#[derive(Clone, Copy)]
struct Group {
    level: usize,
    lower: u32,
    upper: u32,
    first: Option<usize>,
    last: Option<usize>,
    count: usize,
}

#[derive(Clone, Copy)]
struct Node {
    group: usize,
    previous: Option<usize>,
    next: Option<usize>,
    weight: u32,
}

pub(super) struct Weights<'c> {
    pub root: RootElements,
    groups: ProductionSmallVec<'c, [Group; 4]>,
    group_ids: ProductionMap<'c, ([Weight; 3], usize, u32), usize>,
    nodes: ProductionSmallVec<'c, [Node; 8]>,
    control: ProductionControl<'c>,
}

impl<'c> Weights<'c> {
    pub fn new(control: ProductionControl<'c>) -> Self {
        Self {
            root: RootElements::get(),
            groups: ProductionSmallVec::new(control),
            group_ids: ProductionMap::new(control),
            nodes: ProductionSmallVec::new(control),
            control,
        }
    }

    fn common(&self) -> u32 {
        self.root.common() & 0xffff
    }

    fn group(&mut self, element: Element, level: usize, anchor: u32) -> Result<usize, SQLError> {
        let mut parents = [ZERO; 3];
        parents[..level].copy_from_slice(&element.weights[..level]);
        let key = (parents, level, anchor);
        if let Some(&index) = self.group_ids.get(&key) {
            return Ok(index);
        }
        let root = &self.root;
        let (lower, upper) = match level {
            0 => (anchor, root.primary_after(anchor).unwrap_or(anchor)),
            1 if anchor == 0 => (
                root.secondary_boundary() - 0x100,
                u32::from(root.ignorable(true, true).secondary()),
            ),
            1 => {
                let upper = match parents[0] {
                    Weight::Fixed(p) => root.adjacent_secondary(p, anchor, false),
                    Weight::Node(_) if anchor == BEFORE_WEIGHT => self.common(),
                    Weight::Node(_) => root.secondary_boundary(),
                };
                (
                    if anchor == self.common() {
                        root.last_common_secondary()
                    } else {
                        anchor
                    },
                    upper,
                )
            }
            2 if anchor == 0 => (
                root.tertiary_boundary() - 0x100,
                u32::from(
                    root.ignorable(false, true)
                        .non_primary()
                        .tertiary_case_quarternary(TERTIARY_MASK),
                ),
            ),
            2 => {
                let upper = match (parents[0], parents[1]) {
                    (Weight::Fixed(p), Weight::Fixed(s)) => {
                        root.adjacent_tertiary(p, s, anchor, false)
                    }
                    _ if anchor == BEFORE_WEIGHT => self.common(),
                    _ => root.tertiary_boundary(),
                };
                (anchor, upper)
            }
            _ => (anchor, 4),
        };
        let index = self.groups.len();
        self.group_ids.insert_copy(key, index)?;
        self.groups.push(Group {
            level,
            lower,
            upper,
            first: None,
            last: None,
            count: 0,
        })?;
        Ok(index)
    }

    fn preceding_fixed(&self, weights: [Weight; 4], level: usize, weight: u32) -> Option<u32> {
        match (level, weights[0], weights[1]) {
            (0, _, _) => self.root.primary_before(weight),
            (1, Weight::Fixed(p), _) => Some(self.root.adjacent_secondary(p, weight, true)),
            (2, Weight::Fixed(p), Weight::Fixed(s)) => {
                Some(self.root.adjacent_tertiary(p, s, weight, true))
            }
            _ => Some(BEFORE_WEIGHT),
        }
    }

    pub fn insert(
        &mut self,
        element: &mut Element,
        strength: Strength,
        before: bool,
        error: &impl Fn(&str) -> SQLError,
    ) -> Result<(), SQLError> {
        let level = match strength {
            Strength::Primary => 0,
            Strength::Secondary => 1,
            Strength::Tertiary => 2,
            Strength::Quaternary => 3,
            _ => return Ok(()),
        };
        if let Weight::Fixed(p) = element.weights[0] {
            if p >> 24 == u32::from(super::elements::UNASSIGNED_IMPLICIT_BYTE)
                || (level == 0 && (p == 0 || (before && p <= self.root.first_primary())))
            {
                return Err(error("U_UNSUPPORTED_ERROR"));
            }
        }
        if level == 3 && element.strength() == 4 {
            return Err(error("U_UNSUPPORTED_ERROR"));
        }
        let (group, previous) = match element.weights[level] {
            Weight::Node(i) => {
                let node = self.nodes[i];
                (node.group, if before { node.previous } else { Some(i) })
            }
            Weight::Fixed(weight) => {
                let anchor = if before {
                    self.preceding_fixed(element.weights, level, weight)
                        .ok_or_else(|| error("U_UNSUPPORTED_ERROR"))?
                } else {
                    weight
                };
                let g = self.group(*element, level, anchor)?;
                (g, if before { self.groups[g].last } else { None })
            }
        };
        let next = previous.map_or(self.groups[group].first, |i| self.nodes[i].next);
        let i = self.nodes.len();
        self.nodes.push(Node {
            group,
            previous,
            next,
            weight: 0,
        })?;
        if let Some(p) = previous {
            self.nodes[p].next = Some(i);
        } else {
            self.groups[group].first = Some(i);
        }
        if let Some(n) = next {
            self.nodes[n].previous = Some(i);
        } else {
            self.groups[group].last = Some(i);
        }
        self.groups[group].count += 1;
        element.weights[level] = Weight::Node(i);
        for lower in level + 1..4 {
            element.weights[lower] = if lower == 3 {
                ZERO
            } else {
                Weight::Fixed(self.common())
            };
        }
        Ok(())
    }

    pub fn allocate(&mut self, error: &impl Fn(&str) -> SQLError) -> Result<(), SQLError> {
        for group in self.groups.iter() {
            self.control.check()?;
            let overflow = || error("U_BUFFER_OVERFLOW_ERROR");
            let strength = [
                Strength::Primary,
                Strength::Secondary,
                Strength::Tertiary,
                Strength::Quaternary,
            ][group.level];
            let mut sequence = if strength == Strength::Quaternary {
                None
            } else {
                Some(
                    WeightAllocation::new(strength, group.lower, group.upper, group.count)
                        .ok_or_else(overflow)?,
                )
            };
            let mut next = group.first;
            let mut value = group.lower;
            while let Some(i) = next {
                self.control.check()?;
                value = if let Some(seq) = &mut sequence {
                    seq.next().ok_or_else(overflow)?
                } else {
                    value
                        .checked_add(1)
                        .filter(|v| *v < group.upper)
                        .ok_or_else(overflow)?
                };
                self.nodes[i].weight = value;
                next = self.nodes[i].next;
            }
        }
        Ok(())
    }

    pub fn resolve(&self, element: Element) -> CollationElement {
        let [p, s, t, q] = element.weights.map(|w| match w {
            Weight::Fixed(v) => v,
            Weight::Node(i) => self.nodes[i].weight,
        });
        CollationElement::new(
            (u64::from(p) << 32)
                | (u64::from(s) << 16)
                | u64::from(t | (q << 6))
                | u64::from(element.case),
        )
    }
}
