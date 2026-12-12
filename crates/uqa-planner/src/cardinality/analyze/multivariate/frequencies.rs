//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Most common combinations and independent marginal frequencies from the same sample.

use super::{sort_by, CommonGroup, ProductionVec, SQLError, Sample};

#[derive(Clone, Copy)]
struct Group {
    first: usize,
    count: usize,
}

/// PostgreSQL 18 selects frequencies whose relative standard error is at
/// most 20 percent. A complete census has no sampling error.
fn minimum_count(sample: f64, population: f64) -> f64 {
    const MAX_RELATIVE_VARIANCE: f64 = 0.04;
    let delta = population - sample;
    if delta == 0.0 {
        return 0.0;
    }
    sample * delta / (delta + MAX_RELATIVE_VARIANCE * sample * (population - 1.0))
}

impl Sample<'_> {
    fn groups(&self) -> Result<ProductionVec<'_, Group>, SQLError> {
        let mut groups = ProductionVec::<Group>::new(self.control);
        for &id in self.order.iter() {
            self.control.check()?;
            let row = &self.rows[id];
            if row.wide != 0 {
                continue;
            }
            if let Some(group) = groups.as_mut_slice().last_mut() {
                if self.rows[group.first].rank == row.rank {
                    group.count += 1;
                    continue;
                }
            }
            groups.push_copy(Group {
                first: id,
                count: 1,
            })?;
        }
        // The input is in key order. PostgreSQL's tie ordering matters even
        // for equally frequent groups at the selection boundary.
        sort_by(groups.as_mut_slice(), &self.control, &|a, b| {
            Ok(b.count.cmp(&a.count))
        })?;
        Ok(groups)
    }

    pub(super) fn frequencies(
        &self,
        target: usize,
        output: &mut ProductionVec<'_, CommonGroup>,
    ) -> Result<(), SQLError> {
        let groups = self.groups()?;
        let sample = self.rows.len() as f64;
        let minimum = minimum_count(sample, self.population as f64);
        for group in groups.iter().take(target) {
            if (group.count as f64) < minimum {
                break;
            }
            output.push_copy(CommonGroup {
                row: group.first,
                ranks: self.rows[group.first].rank,
                frequency: group.count as f64 / sample,
                base_frequency: 1.0,
            })?;
        }
        if output.is_empty() {
            return Ok(());
        }
        // Only one marginal is live at a time. The denominator covers the
        // original sample, including rows omitted from the common list.
        let mut counts = ProductionVec::new(self.control);
        counts.reserve(self.rows.len())?;
        for _ in 0..self.rows.len() {
            counts.push_copy(0_usize)?;
        }
        for dimension in 0..self.dimensions.len() {
            for group in groups.iter() {
                self.control.check()?;
                let rank = self.rows[group.first].rank[dimension];
                counts.as_mut_slice()[rank] += group.count;
            }
            for item in output.as_mut_slice() {
                self.control.check()?;
                let rank = self.rows[item.row].rank[dimension];
                item.base_frequency *= counts[rank] as f64 / sample;
            }
            for group in groups.iter() {
                self.control.check()?;
                counts.as_mut_slice()[self.rows[group.first].rank[dimension]] = 0;
            }
        }
        Ok(())
    }
}
