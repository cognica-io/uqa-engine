//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Comparison order for `PostgreSQL` 18 B-tree builds (`lib/sort_template.h`).
//! Every pair of distinct tuples either has a strict order, including the
//! final heap position, or stops the sort. No equal pivot group can accumulate.

use super::comparison::{Comparison, Stop};

// These boundaries and sample positions determine which violation is observed.
const MIDDLE_PIVOT: u64 = 7;
const MEDIAN_OF_NINE_THRESHOLD: u64 = 40;

impl Comparison<'_, '_> {
    fn median(&mut self, first: u64, middle: u64, last: u64) -> Result<u64, Stop> {
        let ascending = self.compare(first, middle)?.is_lt();
        if self.compare(middle, last)?.is_lt() == ascending {
            return Ok(middle);
        }
        if self.compare(first, last)?.is_lt() == ascending {
            Ok(last)
        } else {
            Ok(first)
        }
    }

    fn pivot(&mut self, start: u64, end: u64) -> Result<u64, Stop> {
        let count = end - start;
        let middle = start + count / 2;
        let last = end - 1;
        if count == MIDDLE_PIVOT {
            return Ok(middle);
        }
        if count > MEDIAN_OF_NINE_THRESHOLD {
            let interval = count / 8;
            let left = self.median(start, start + interval, start + 2 * interval)?;
            let center = self.median(middle - interval, middle, middle + interval)?;
            let right = self.median(last - 2 * interval, last - interval, last)?;
            return self.median(left, center, right);
        }
        self.median(start, middle, last)
    }

    fn partition(&mut self, start: u64, end: u64) -> Result<u64, Stop> {
        let pivot = self.pivot(start, end)?;
        self.keys.rows.swap(start, pivot)?;
        let mut low = start + 1;
        let mut high = end - 1;
        loop {
            while low <= high && self.compare(low, start)?.is_lt() {
                low += 1;
            }
            while low <= high && self.compare(high, start)?.is_gt() {
                high -= 1;
            }
            if low > high {
                break;
            }
            self.keys.rows.swap(low, high)?;
            low += 1;
            high -= 1;
        }
        self.keys.rows.swap(start, high)?;
        Ok(high)
    }

    pub(super) fn order(&mut self, mut start: u64, mut end: u64) -> Result<(), Stop> {
        while end - start >= MIDDLE_PIVOT {
            let mut next = start + 1;
            while next < end && self.compare(next - 1, next)?.is_lt() {
                next += 1;
            }
            if next == end {
                return Ok(());
            }
            let pivot = self.partition(start, end)?;
            // Processing the smaller part first bounds recursion logarithmically.
            // The left part wins a tie, which is observable for repeated keys.
            if pivot - start <= end - (pivot + 1) {
                self.order(start, pivot)?;
                start = pivot + 1;
            } else {
                self.order(pivot + 1, end)?;
                end = pivot;
            }
        }
        for next in start + 1..end {
            let mut cursor = next;
            while cursor > start && self.compare(cursor - 1, cursor)?.is_gt() {
                self.keys.rows.swap(cursor - 1, cursor)?;
                cursor -= 1;
            }
        }
        Ok(())
    }
}
