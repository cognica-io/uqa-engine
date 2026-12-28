//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exact distribution statistics from stable Core-ordered observations, without population-sized maps.

use super::{ColumnStatistics, ColumnStats};
use std::cmp::Ordering;
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    Value,
};
use uqa_sql::SQLError;

mod distribution;
mod expression;
pub use expression::{collect_expression, ExpressionStatistics};
pub mod multivariate;
mod statistics;
use crate::scratch::Buffer;
use distribution::{Distribution, ResidualHistogram};
pub use statistics::{build_sample, build_sample_with_defaults, StatisticsInput};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
pub struct ColumnObservationCounts {
    /// Per-attribute distribution size for a selected column. Disabled columns never enter the sample.
    pub target: Option<std::num::NonZeroU16>,
    pub nulls: u64,
    pub omitted: u64,
    pub comparable: u64,
    pub total_width: Option<u64>,
    pub fixed_width: Option<i32>,
    pub estimated_population: Option<u64>,
    pub ordered: bool,
}

impl Default for ColumnObservationCounts {
    fn default() -> Self {
        Self {
            target: None,
            nulls: 0,
            omitted: 0,
            comparable: 0,
            total_width: None,
            fixed_width: None,
            estimated_population: None,
            ordered: true,
        }
    }
}

/// Storage and physical sorting belong to the caller. This fold retains only one equality group and the requested histogram/MCV output per column.
pub fn collect_statistics(
    row_count: u64,
    counts: &[ColumnObservationCounts],
    values: impl IntoIterator<Item = Result<(usize, Value), SQLError>>,
    histogram_values: usize,
    mcv_values: usize,
) -> Result<Vec<ColumnStats>, SQLError> {
    Ok(collect_statistics_with_control(
        row_count,
        counts,
        values,
        histogram_values,
        mcv_values,
        ProductionControl::uncontrolled(),
    )?
    .into_uncontrolled()
    .expect("ordinary statistics producer"))
}

/// Replayable two-pass statistics collection that computes exact residual-population histograms excluding MCVs whenever a column has both MCVs and at least two residual comparable values.
pub fn collect_statistics_with_passes<I>(
    row_count: u64,
    counts: &[ColumnObservationCounts],
    first_pass: I,
    second_pass: impl FnOnce() -> Result<I, SQLError>,
    histogram_values: usize,
    mcv_values: usize,
) -> Result<Vec<ColumnStats>, SQLError>
where
    I: IntoIterator<Item = Result<(usize, Value), SQLError>>,
{
    Ok(collect_statistics_with_control_and_passes(
        row_count,
        counts,
        first_pass,
        second_pass,
        histogram_values,
        mcv_values,
        ProductionControl::uncontrolled(),
    )?
    .into_uncontrolled()
    .expect("ordinary statistics producer"))
}

#[derive(Clone, Copy)]
enum ValueOrder<'a> {
    Core,
    SQL {
        collation: u32,
        catalog: Option<&'a dyn uqa_sql::expr::SQLValueCatalog>,
    },
}

impl ValueOrder<'_> {
    fn compare(
        self,
        left: &Value,
        right: &Value,
        control: &ProductionControl<'_>,
    ) -> Result<Ordering, SQLError> {
        match self {
            Self::Core => Ok(left.cmp_with_control(right, control)?),
            Self::SQL { collation, catalog } => {
                uqa_sql::expr::compare_typed_values_with_catalog_and_collation(
                    left, right, collation, control, catalog,
                )
            }
        }
    }
}

#[derive(Clone, Copy)]
struct DistributionLimits<'a> {
    order: ValueOrder<'a>,
    histogram_values: usize,
    mcv_values: usize,
}

/// Admit distribution scratch and retained copies before allocation. Incoming observations retain their caller's storage ownership; this producer borrows each observation and owns its own copies. Comparisons use Core's controlled value ordering, including its temporary numeric and JSON storage.
pub fn collect_statistics_with_control(
    row_count: u64,
    counts: &[ColumnObservationCounts],
    values: impl IntoIterator<Item = Result<(usize, Value), SQLError>>,
    histogram_values: usize,
    mcv_values: usize,
    control: ProductionControl<'_>,
) -> Result<Produced<Vec<ColumnStats>>, SQLError> {
    let mut output = ProductionVec::new(control);
    fold_statistics_with_passes(
        row_count,
        counts.iter().copied().map(|count| ((), count)),
        values,
        None::<fn() -> Result<std::iter::Empty<Result<(usize, Value), SQLError>>, SQLError>>,
        DistributionLimits {
            order: ValueOrder::Core,
            histogram_values,
            mcv_values,
        },
        control,
        |(), stats| Ok(output.push_produced(stats)?),
    )?;
    Ok(output.finish()?)
}

/// Controlled two-pass statistics collection producing exact residual-population histograms excluding MCVs.
pub fn collect_statistics_with_control_and_passes<I>(
    row_count: u64,
    counts: &[ColumnObservationCounts],
    first_pass: I,
    second_pass: impl FnOnce() -> Result<I, SQLError>,
    histogram_values: usize,
    mcv_values: usize,
    control: ProductionControl<'_>,
) -> Result<Produced<Vec<ColumnStats>>, SQLError>
where
    I: IntoIterator<Item = Result<(usize, Value), SQLError>>,
{
    let mut output = ProductionVec::new(control);
    fold_statistics_with_passes(
        row_count,
        counts.iter().copied().map(|count| ((), count)),
        first_pass,
        Some(second_pass),
        DistributionLimits {
            order: ValueOrder::Core,
            histogram_values,
            mcv_values,
        },
        control,
        |(), stats| Ok(output.push_produced(stats)?),
    )?;
    Ok(output.finish()?)
}

/// Publish a completed immutable catalog generation while retaining each column's admitted output. Duplicate names replace the earlier entry and release its payload immediately, as in the ordinary map collector.
pub fn collect_named_statistics<'a>(
    row_count: u64,
    columns: impl IntoIterator<Item = (&'a str, ColumnObservationCounts)>,
    values: impl IntoIterator<Item = Result<(usize, Value), SQLError>>,
    histogram_values: usize,
    mcv_values: usize,
    control: ProductionControl<'_>,
) -> Result<ColumnStatistics, SQLError> {
    let mut output = super::stats::columns::Builder::new(control);
    fold_statistics_with_passes(
        row_count,
        columns,
        values,
        None::<fn() -> Result<std::iter::Empty<Result<(usize, Value), SQLError>>, SQLError>>,
        DistributionLimits {
            order: ValueOrder::Core,
            histogram_values,
            mcv_values,
        },
        control,
        |name, stats| output.insert(name, stats),
    )?;
    output.finish()
}

/// One value in distribution order. A ranked producer also supplies its
/// ordinal among the retained observations of this column before sorting.
pub struct ColumnObservation {
    column: usize,
    value: Value,
    position: Option<u64>,
}
impl From<(usize, Value)> for ColumnObservation {
    fn from((column, value): (usize, Value)) -> Self {
        Self {
            column,
            value,
            position: None,
        }
    }
}
impl From<(usize, Value, u64)> for ColumnObservation {
    fn from((column, value, position): (usize, Value, u64)) -> Self {
        Self {
            column,
            value,
            position: Some(position),
        }
    }
}

/// Publish a completed immutable catalog generation with exact residual-population histograms excluding MCVs. The second pass runs only when at least one column retains both MCVs and residual comparable values.
pub fn collect_named_statistics_with_passes<'a, I, O>(
    row_count: u64,
    columns: impl IntoIterator<Item = (&'a str, ColumnObservationCounts)>,
    first_pass: I,
    second_pass: impl FnOnce() -> Result<I, SQLError>,
    histogram_values: usize,
    mcv_values: usize,
    control: ProductionControl<'_>,
) -> Result<ColumnStatistics, SQLError>
where
    I: IntoIterator<Item = Result<O, SQLError>>,
    O: Into<ColumnObservation>,
{
    let mut output = super::stats::columns::Builder::new(control);
    fold_statistics_with_passes(
        row_count,
        columns,
        first_pass,
        Some(second_pass),
        DistributionLimits {
            order: ValueOrder::Core,
            histogram_values,
            mcv_values,
        },
        control,
        |name, stats| output.insert(name, stats),
    )?;
    output.finish()
}

fn fold_statistics_with_passes<N, I1, I2, O>(
    row_count: u64,
    counts: impl IntoIterator<Item = (N, ColumnObservationCounts)>,
    first_pass: I1,
    second_pass: Option<impl FnOnce() -> Result<I2, SQLError>>,
    limits: DistributionLimits<'_>,
    control: ProductionControl<'_>,
    mut retain: impl FnMut(N, Produced<ColumnStats>) -> Result<(), SQLError>,
) -> Result<(), SQLError>
where
    I1: IntoIterator<Item = Result<O, SQLError>>,
    O: Into<ColumnObservation>,
    I2: IntoIterator<Item = Result<O, SQLError>>,
{
    if limits.histogram_values < 2 {
        return Err(invalid("ANALYZE histogram requires two boundary slots"));
    }
    control.check()?;
    let mut columns = Buffer::new(control);
    for (name, counts) in counts {
        control.check()?;
        columns.push((name, Distribution::new(row_count, counts, limits, control)))?;
    }
    for item in first_pass {
        let ColumnObservation {
            column,
            value,
            position,
        } = item?.into();
        control.check()?;
        columns
            .get_mut(column)
            .ok_or_else(|| invalid("ANALYZE value has an unknown column"))?
            .1
            .observe(&value, position)?;
    }
    let has_second_pass = second_pass.is_some();
    let mut finished = Buffer::new(control);
    let mut needs_pass2 = false;
    for (name, column) in columns {
        control.check()?;
        let pass1 = column.finish_pass1(has_second_pass)?;
        let residual = match pass1.residual_histogram {
            Some(spec) => {
                needs_pass2 = true;
                Some(ResidualHistogram::new(
                    spec.total,
                    spec.num_hist,
                    spec.ordered,
                    &pass1.stats.mcv_values,
                    limits.order,
                    control,
                )?)
            }
            None => None,
        };
        finished.push((name, pass1.stats, residual))?;
    }
    if needs_pass2 {
        if let Some(make_second) = second_pass {
            for item in make_second()? {
                let ColumnObservation { column, value, .. } = item?.into();
                control.check()?;
                let (_, stats, residual) = finished
                    .get_mut(column)
                    .ok_or_else(|| invalid("ANALYZE value has an unknown column"))?;
                if let Some(residual) = residual.as_mut() {
                    residual.observe(&value, &stats.mcv_values)?;
                }
            }
        }
    }
    for (name, stats, residual) in finished {
        control.check()?;
        let stats = if let Some(residual) = residual {
            let (mut inner, stats_memory) = stats.into_parts();
            let (histogram, hist_memory) = residual.finish()?.into_parts();
            inner.histogram = histogram;
            let combined = control.combine(stats_memory, hist_memory);
            control.finish(inner, combined)?
        } else {
            stats
        };
        retain(name, stats)?;
    }
    Ok(())
}

fn invalid(message: &str) -> SQLError {
    SQLError::Internal(message.into())
}

fn overflow() -> SQLError {
    invalid("ANALYZE observation count overflow")
}
