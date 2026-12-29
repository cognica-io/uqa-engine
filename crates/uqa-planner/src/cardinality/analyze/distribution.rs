//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    invalid, overflow, Buffer, ColumnObservationCounts, ColumnStats, DistributionLimits, Ordering,
    Produced, ProductionControl, ProductionVec, SQLError, Value, ValueOrder,
};

pub(super) fn is_comparable(value: &Value, ordered: bool) -> bool {
    uqa_sql::catalog::is_histogram_comparable_value(value, ordered)
}

pub(super) struct ResidualHistogramSpec {
    pub(super) total: u64,
    pub(super) num_hist: u64,
    pub(super) ordered: bool,
}

pub(super) struct Pass1Output {
    pub(super) stats: Produced<ColumnStats>,
    pub(super) residual_histogram: Option<ResidualHistogramSpec>,
}

/// Exact `PostgreSQL` 18 `compute_scalar_stats` histogram position stepper (`pos = floor(i * (nvals - 1) / (num_hist - 1))`).
struct HistogramStepper {
    num_hist: u64,
    emitted: u64,
    pos: u64,
    posfrac: u64,
    delta: u64,
    deltafrac: u64,
}

impl HistogramStepper {
    fn new(nvals: u64, num_hist: u64) -> Self {
        let num_hist = num_hist.min(nvals);
        if nvals < 2 || num_hist < 2 {
            return Self {
                num_hist: 0,
                emitted: 0,
                pos: 0,
                posfrac: 0,
                delta: 0,
                deltafrac: 0,
            };
        }
        let bins = num_hist - 1;
        let span = nvals - 1;
        Self {
            num_hist,
            emitted: 0,
            pos: 0,
            posfrac: 0,
            delta: span / bins,
            deltafrac: span % bins,
        }
    }

    fn matches(&self, index: u64) -> bool {
        self.emitted < self.num_hist && index == self.pos
    }

    fn advance(&mut self) {
        self.emitted += 1;
        if self.emitted < self.num_hist {
            let bins = self.num_hist - 1;
            self.pos += self.delta;
            self.posfrac += self.deltafrac;
            if self.posfrac >= bins {
                self.pos += 1;
                self.posfrac -= bins;
            }
        }
    }
}

pub(super) struct Distribution<'a> {
    order: ValueOrder<'a>,
    row_count: u64,
    distinct_count: u64,
    comparable_distinct_count: u64,
    repeated_distinct_count: u64,
    min: Option<Produced<Value>>,
    max: Option<Produced<Value>>,
    histogram: ProductionVec<'a, Value>,
    histogram_values: usize,
    pass1_num_hist: u64,
    stepper: HistogramStepper,
    counts: ColumnObservationCounts,
    group: Option<(Produced<Value>, u64)>,
    common: Buffer<(Produced<Value>, u64)>,
    common_limit: usize,
    comparable_seen: u64,
    retained_seen: u64,
    rank_product: Option<f64>,
    control: ProductionControl<'a>,
}

impl<'a> Distribution<'a> {
    pub(super) fn new(
        row_count: u64,
        counts: ColumnObservationCounts,
        limits: DistributionLimits<'a>,
        control: ProductionControl<'a>,
    ) -> Self {
        let DistributionLimits {
            histogram_values,
            mcv_values: common_limit,
            order,
        } = limits;
        let (histogram_values, common_limit) =
            counts
                .target
                .map_or((histogram_values, common_limit), |target| {
                    let buckets = usize::from(target.get());
                    (buckets + 1, buckets)
                });
        let pass1_num_hist = counts.comparable.min(histogram_values as u64);
        Self {
            row_count,
            distinct_count: counts.omitted,
            comparable_distinct_count: 0,
            repeated_distinct_count: 0,
            min: None,
            max: None,
            histogram: ProductionVec::new(control),
            histogram_values,
            pass1_num_hist,
            stepper: HistogramStepper::new(counts.comparable, pass1_num_hist),
            counts,
            group: None,
            common: Buffer::new(control),
            common_limit,
            comparable_seen: 0,
            retained_seen: 0,
            rank_product: counts.ordered.then_some(0.0),
            order,
            control,
        }
    }

    pub(super) fn observe(&mut self, value: &Value, position: Option<u64>) -> Result<(), SQLError> {
        self.control.check()?;
        self.rank_product = self
            .rank_product
            .zip(position)
            .map(|(sum, original)| sum + self.retained_seen as f64 * original as f64);
        self.retained_seen = self.retained_seen.checked_add(1).ok_or_else(overflow)?;
        if is_comparable(value, self.counts.ordered) {
            self.observe_comparable(value)?;
        }
        if let Some((previous, count)) = self.group.as_mut() {
            match self.order.compare(previous, value, &self.control)? {
                Ordering::Greater => return Err(invalid("ANALYZE values are not ordered")),
                Ordering::Equal => {
                    *count = count.checked_add(1).ok_or_else(overflow)?;
                    return Ok(());
                }
                Ordering::Less => self.finish_group()?,
            }
        }
        self.group = Some((self.control.copy_value(value)?, 1));
        Ok(())
    }

    fn observe_comparable(&mut self, value: &Value) -> Result<(), SQLError> {
        if self.comparable_seen == 0 {
            self.min = Some(self.control.copy_value(value)?);
        }
        if self.stepper.matches(self.comparable_seen) {
            self.histogram
                .push_produced(self.control.copy_value(value)?)?;
            self.stepper.advance();
        }
        // The old maximum's payload and lease retire together when the new copy replaces it.
        self.max = Some(self.control.copy_value(value)?);
        self.comparable_seen += 1;
        Ok(())
    }

    fn finish_group(&mut self) -> Result<(), SQLError> {
        let Some(group) = self.group.take() else {
            return Ok(());
        };
        self.distinct_count = self.distinct_count.checked_add(1).ok_or_else(overflow)?;
        if is_comparable(&group.0, self.counts.ordered) {
            self.comparable_distinct_count = self
                .comparable_distinct_count
                .checked_add(1)
                .ok_or_else(overflow)?;
        }
        // PostgreSQL 18 compute_scalar_stats only considers repeated values (count >= 2) as MCV candidates.
        if group.1 < 2 {
            return Ok(());
        }
        self.repeated_distinct_count = self
            .repeated_distinct_count
            .checked_add(1)
            .ok_or_else(overflow)?;
        if self.common_limit == 0 {
            return Ok(());
        }
        let (mut lower, mut upper) = (0, self.common.len());
        while lower < upper {
            self.control.check()?;
            let middle = lower + (upper - lower) / 2;
            let (value, count) = &self.common[middle];
            if *count > group.1
                || (*count == group.1
                    && self.order.compare(value, &group.0, &self.control)? == Ordering::Less)
            {
                lower = middle + 1;
            } else {
                upper = middle;
            }
        }
        if lower < self.common_limit {
            // Evict the losing owner before insertion, without growing beyond the retained candidate limit.
            if self.common.len() == self.common_limit {
                self.common.pop();
            }
            self.common.push(group)?;
            self.common[lower..].rotate_right(1);
        }
        Ok(())
    }

    fn compute_stadistinct_and_mcv_count(&self) -> (Option<f32>, usize) {
        if self.row_count == 0 {
            return (None, 0);
        }
        if self.counts.nulls >= self.row_count || self.distinct_count == 0 {
            return (Some(0.0), 0);
        }
        let samplerows = self.row_count as f64;
        let totalrows = self
            .counts
            .estimated_population
            .unwrap_or(self.row_count)
            .max(self.row_count) as f64;
        let stanullfrac = self.counts.nulls as f64 / samplerows;
        let ndistinct_sample = self.distinct_count.saturating_sub(self.counts.omitted);
        let stadistinct = estimate_pg_stadistinct(
            self.row_count,
            self.counts.nulls,
            self.counts.omitted,
            ndistinct_sample,
            self.repeated_distinct_count,
            totalrows,
            stanullfrac,
        );
        let keep_mcv = if self.common.is_empty() {
            0
        } else {
            let complete_list = self.repeated_distinct_count == ndistinct_sample
                && self.counts.omitted == 0
                && stadistinct > 0.0
                && self.repeated_distinct_count <= self.common_limit as u64;
            if complete_list {
                self.common.len()
            } else {
                analyze_mcv_list(
                    &self.common,
                    stadistinct,
                    stanullfrac,
                    self.row_count,
                    totalrows,
                )
            }
        };
        (Some(stadistinct as f32), keep_mcv)
    }

    #[cfg(test)]
    pub(super) fn finish(self) -> Result<Produced<ColumnStats>, SQLError> {
        Ok(self.finish_pass1(false)?.stats)
    }

    fn sample_correlation(&self) -> Result<Option<f32>, SQLError> {
        let retained = self
            .row_count
            .checked_sub(self.counts.nulls)
            .and_then(|count| count.checked_sub(self.counts.omitted))
            .ok_or_else(|| invalid("invalid ANALYZE observation counts"))?;
        if retained != self.retained_seen || self.counts.comparable != self.comparable_seen {
            return Err(invalid("incomplete ANALYZE observations"));
        }
        // PostgreSQL ranks the retained non-null sample, breaking ties by
        // physical order. Both permutations have equal sums and squares.
        Ok(self.rank_product.filter(|_| retained > 1).map(|product| {
            let n = retained as f64;
            let sum = n * (n - 1.) / 2.;
            let squares = n * (n - 1.) * (2. * n - 1.) / 6.;
            ((n * product - sum * sum) / (n * squares - sum * sum)) as f32
        }))
    }

    pub(super) fn finish_pass1(mut self, has_second_pass: bool) -> Result<Pass1Output, SQLError> {
        self.finish_group()?;
        let correlation = self.sample_correlation()?;
        let (pg_stadistinct, keep_mcv) = self.compute_stadistinct_and_mcv_count();
        let mut values = ProductionVec::new(self.control);
        let mut frequencies = ProductionVec::new(self.control);
        let mut mcv_comparable_count = 0u64;
        let mut mcv_comparable_distinct = 0u64;
        for (value, count) in self.common.into_iter().take(keep_mcv) {
            self.control.check()?;
            if is_comparable(&value, self.counts.ordered) {
                mcv_comparable_count = mcv_comparable_count
                    .checked_add(count)
                    .ok_or_else(overflow)?;
                mcv_comparable_distinct = mcv_comparable_distinct
                    .checked_add(1)
                    .ok_or_else(overflow)?;
            }
            let frequency = count as f64 / self.row_count as f64;
            values.push_produced(value)?;
            frequencies.push_copy(frequency)?;
        }
        let residual_comparable_count = self.counts.comparable.saturating_sub(mcv_comparable_count);
        let residual_distinct_count = self
            .comparable_distinct_count
            .saturating_sub(mcv_comparable_distinct);
        let target_num_hist = residual_distinct_count.min(self.histogram_values as u64);
        let (mcv_values, mcv_owned) = values.finish()?.into_parts();
        let (mcv_frequencies, freq_owned) = frequencies.finish()?.into_parts();
        let residual_histogram = if target_num_hist < 2 || residual_comparable_count < 2 {
            self.histogram = ProductionVec::new(self.control);
            None
        } else if mcv_values.is_empty() && target_num_hist == self.pass1_num_hist {
            None
        } else if has_second_pass {
            self.histogram = ProductionVec::new(self.control);
            Some(ResidualHistogramSpec {
                total: residual_comparable_count,
                num_hist: target_num_hist,
                ordered: self.counts.ordered,
            })
        } else {
            self.histogram =
                filter_mcv_from_histogram(self.histogram, &mcv_values, self.order, self.control)?;
            None
        };
        let (histogram, mut memory) = self.histogram.finish()?.into_parts();
        memory = self.control.combine(memory, mcv_owned);
        memory = self.control.combine(memory, freq_owned);
        let min_value = self.min.map(|value| {
            let (value, owned) = value.into_parts();
            memory = self.control.combine(memory.take(), owned);
            value
        });
        let max_value = self.max.map(|value| {
            let (value, owned) = value.into_parts();
            memory = self.control.combine(memory.take(), owned);
            value
        });
        let avg_width = compute_avg_width(self.row_count, self.counts);
        // Scale sample counts after all distribution calculations. Keep
        // observed support for low-cardinality categories.
        let row_count = self.counts.estimated_population.unwrap_or(self.row_count);
        let scaled = |count: u64| {
            if row_count == self.row_count || self.row_count == 0 {
                count
            } else {
                (count as f64 * row_count as f64 / self.row_count as f64).round() as u64
            }
        };
        let null_count = scaled(self.counts.nulls);
        let distinct_count = if self.distinct_count > self.row_count / 10 {
            scaled(self.distinct_count).min(row_count.saturating_sub(null_count))
        } else {
            self.distinct_count
        };
        let stats = self.control.finish(
            ColumnStats {
                row_count,
                distribution_row_count: None,
                null_count,
                distinct_count,
                avg_width,
                inherited: None,
                pg_stadistinct,
                correlation,
                min_value,
                max_value,
                histogram,
                mcv_values,
                mcv_frequencies,
                local_stats: None,
            },
            memory,
        )?;
        Ok(Pass1Output {
            stats,
            residual_histogram,
        })
    }
}

pub(super) fn compute_avg_width(row_count: u64, counts: ColumnObservationCounts) -> Option<i32> {
    if let Some(fixed) = counts.fixed_width {
        return Some(fixed);
    }
    let non_null = row_count.saturating_sub(counts.nulls);
    counts.total_width.map(|total| {
        total
            .checked_div(non_null)
            .map_or(0, |width| width.min(i32::MAX as u64) as i32)
    })
}

/// The finite population estimate shared by scalar and multivariate statistics.
/// Each observed singleton contributes to the estimated unseen population.
pub(super) fn estimate_distinct(
    sample: f64,
    distinct: f64,
    singletons: f64,
    population: f64,
) -> f64 {
    if population <= 0.0 {
        return 0.0;
    }
    let estimate = (sample * distinct) / ((sample - singletons) + singletons * sample / population);
    (estimate.max(distinct).min(population) + 0.5).floor()
}

fn estimate_pg_stadistinct(
    samplerows: u64,
    nulls: u64,
    toowide: u64,
    ndistinct_sample: u64,
    nmultiple: u64,
    totalrows: f64,
    stanullfrac: f64,
) -> f64 {
    let mut stadistinct = if nmultiple == 0 {
        -(1.0 - stanullfrac)
    } else if toowide == 0 && nmultiple == ndistinct_sample {
        ndistinct_sample as f64
    } else {
        let f1 = (ndistinct_sample
            .saturating_sub(nmultiple)
            .saturating_add(toowide)) as f64;
        let d = f1 + nmultiple as f64;
        let n = samplerows.saturating_sub(nulls) as f64;
        let cap_n = totalrows * (1.0 - stanullfrac);
        estimate_distinct(n, d, f1, cap_n)
    };
    if stadistinct > 0.1 * totalrows {
        stadistinct = -(stadistinct / totalrows);
    }
    stadistinct
}

/// Exact `PostgreSQL` 18 `analyze_mcv_list` significance pruning for partial samples (`samplerows < totalrows`).
fn analyze_mcv_list(
    common: &Buffer<(Produced<Value>, u64)>,
    stadistinct: f64,
    stanullfrac: f64,
    samplerows: u64,
    totalrows: f64,
) -> usize {
    let mut num_mcv = common.len();
    if num_mcv == 0 || samplerows as f64 >= totalrows || totalrows <= 1.0 {
        return num_mcv;
    }
    let ndistinct_table = if stadistinct < 0.0 {
        -stadistinct * totalrows
    } else {
        stadistinct
    };
    let n = samplerows as f64;
    let mut sumcount: f64 = common[..num_mcv - 1]
        .iter()
        .map(|(_, count)| *count as f64)
        .sum();
    while num_mcv > 0 {
        let mut selec = (1.0 - sumcount / n - stanullfrac).clamp(0.0, 1.0);
        let otherdistinct = ndistinct_table - (num_mcv - 1) as f64;
        if otherdistinct > 1.0 {
            selec /= otherdistinct;
        }
        let count = common[num_mcv - 1].1 as f64;
        let k = totalrows * count / n;
        let variance =
            n * k * (totalrows - k) * (totalrows - n) / (totalrows * totalrows * (totalrows - 1.0));
        let stddev = variance.max(0.0).sqrt();
        if count > selec * n + 2.0 * stddev + 0.5 {
            break;
        }
        num_mcv -= 1;
        if num_mcv == 0 {
            break;
        }
        sumcount -= common[num_mcv - 1].1 as f64;
    }
    num_mcv
}

pub(super) fn filter_mcv_from_histogram<'a>(
    histogram: ProductionVec<'a, Value>,
    mcv_values: &[Value],
    order: ValueOrder<'a>,
    control: ProductionControl<'a>,
) -> Result<ProductionVec<'a, Value>, SQLError> {
    let mut filtered = ProductionVec::new(control);
    let full = histogram.finish()?;
    for value in full.iter() {
        control.check()?;
        let mut is_mcv = false;
        for mcv in mcv_values {
            if order.compare(value, mcv, &control)? == Ordering::Equal {
                is_mcv = true;
                break;
            }
        }
        if !is_mcv {
            filtered.push_produced(control.copy_value(value)?)?;
        }
    }
    drop(full);
    Ok(if filtered.len() >= 2 {
        filtered
    } else {
        ProductionVec::new(control)
    })
}

pub(super) struct ResidualHistogram<'a> {
    order: ValueOrder<'a>,
    total: u64,
    seen: u64,
    ordered: bool,
    stepper: HistogramStepper,
    histogram: ProductionVec<'a, Value>,
    sorted_mcv_indices: Buffer<usize>,
    control: ProductionControl<'a>,
}

impl<'a> ResidualHistogram<'a> {
    pub(super) fn new(
        residual_comparable: u64,
        num_hist: u64,
        ordered: bool,
        mcv_values: &[Value],
        order: ValueOrder<'a>,
        control: ProductionControl<'a>,
    ) -> Result<Self, SQLError> {
        let mut sorted_mcv_indices = Buffer::<usize>::new(control);
        for index in 0..mcv_values.len() {
            control.check()?;
            let mut lower = 0;
            let mut upper = sorted_mcv_indices.len();
            while lower < upper {
                control.check()?;
                let middle = lower + (upper - lower) / 2;
                let existing = &mcv_values[sorted_mcv_indices[middle]];
                if order.compare(existing, &mcv_values[index], &control)? == Ordering::Less {
                    lower = middle + 1;
                } else {
                    upper = middle;
                }
            }
            sorted_mcv_indices.push(index)?;
            sorted_mcv_indices[lower..].rotate_right(1);
        }
        Ok(Self {
            total: residual_comparable,
            seen: 0,
            ordered,
            stepper: HistogramStepper::new(residual_comparable, num_hist),
            histogram: ProductionVec::new(control),
            sorted_mcv_indices,
            order,
            control,
        })
    }

    pub(super) fn observe(&mut self, value: &Value, mcv_values: &[Value]) -> Result<(), SQLError> {
        self.control.check()?;
        if !is_comparable(value, self.ordered) || self.contains_mcv(value, mcv_values)? {
            return Ok(());
        }
        if self.stepper.matches(self.seen) {
            self.histogram
                .push_produced(self.control.copy_value(value)?)?;
            self.stepper.advance();
        }
        self.seen = self.seen.checked_add(1).ok_or_else(overflow)?;
        Ok(())
    }

    fn contains_mcv(&self, value: &Value, mcv_values: &[Value]) -> Result<bool, SQLError> {
        let mut lower = 0;
        let mut upper = self.sorted_mcv_indices.len();
        while lower < upper {
            self.control.check()?;
            let middle = lower + (upper - lower) / 2;
            let candidate = &mcv_values[self.sorted_mcv_indices[middle]];
            match self.order.compare(candidate, value, &self.control)? {
                Ordering::Less => lower = middle + 1,
                Ordering::Greater => upper = middle,
                Ordering::Equal => return Ok(true),
            }
        }
        Ok(false)
    }

    pub(super) fn finish(self) -> Result<Produced<Vec<Value>>, SQLError> {
        if self.seen != self.total {
            return Err(invalid("incomplete ANALYZE residual observations"));
        }
        Ok(self.histogram.finish()?)
    }
}
