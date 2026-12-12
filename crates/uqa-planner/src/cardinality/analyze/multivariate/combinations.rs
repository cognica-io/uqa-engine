//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lexicographic subsets of a statistics definition in catalog attribute order.

use super::{Attributes, Dimension, Ordering, Row, MAX_DIMENSIONS};

pub(super) struct Projection {
    indices: [usize; MAX_DIMENSIONS],
    length: usize,
}

impl Projection {
    pub(super) fn new(length: usize) -> Self {
        Self {
            indices: std::array::from_fn(|i| i),
            length,
        }
    }

    pub(super) fn positions(&self) -> &[usize] {
        &self.indices[..self.length]
    }

    pub(super) fn mask(&self) -> u16 {
        self.positions()
            .iter()
            .fold(0, |mask, &index| mask | (1 << index))
    }

    pub(super) fn attributes(&self, dimensions: &[Dimension<'_>]) -> Attributes {
        let mut numbers = [0; MAX_DIMENSIONS];
        for (slot, &i) in numbers.iter_mut().zip(self.positions()) {
            *slot = dimensions[i].attribute;
        }
        Attributes {
            numbers,
            length: self.length,
        }
    }

    pub(super) fn compare(&self, a: &Row, b: &Row) -> Ordering {
        for &i in self.positions() {
            let cmp = a.rank[i].cmp(&b.rank[i]);
            if cmp != Ordering::Equal {
                return cmp;
            }
        }
        Ordering::Equal
    }

    pub(super) fn advance(&mut self, dimensions: usize) -> bool {
        let base = dimensions - self.length;
        for pos in (0..self.length).rev() {
            if self.indices[pos] < base + pos {
                self.indices[pos] += 1;
                for next in pos + 1..self.length {
                    self.indices[next] = self.indices[next - 1] + 1;
                }
                return true;
            }
        }
        false
    }
}
