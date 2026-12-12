//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scalar distributions for expression keys use the key's collation for
//! ranking, MCV membership and residual histogram boundaries.

use super::{
    distribution::is_comparable, fold_statistics_with_passes, overflow, ColumnObservationCounts,
    ColumnStats, DistributionLimits, ValueOrder,
};
use crate::cardinality::stored_column_statistics::limits;
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    Value,
};
use uqa_sql::{catalog, expr::SQLValueCatalog, postgres_sort::sort_by, SQLError};

pub struct ExpressionStatistics {
    pub distribution: Produced<ColumnStats>,
    pub correlation: Option<f32>,
}

pub fn collect_expression(
    input: &super::StatisticsInput<'_>,
    target: usize,
    catalog: Option<&dyn SQLValueCatalog>,
    control: ProductionControl<'_>,
) -> Result<ExpressionStatistics, SQLError> {
    let super::StatisticsInput {
        values,
        ty,
        collation,
        stored_datum,
        ..
    } = *input;
    let datum_width = if stored_datum {
        catalog::pg_typed_value_storage_width_with_control
    } else {
        catalog::pg_expression_width_with_control
    };
    let order = ValueOrder::SQL { collation, catalog };
    let mut counts = ColumnObservationCounts {
        ordered: catalog::pg_type_supports_scalar_histogram(ty),
        fixed_width: catalog::pg_fixed_type_width(ty),
        ..Default::default()
    };
    let equality = catalog::index::operator_classes::has_default_btree_operator_class(ty)
        || catalog::index::operator_classes::has_default_hash_operator_class(ty);
    let mut width = 0u64;
    let mut rows = ProductionVec::new(control);
    for (i, value) in values.iter().enumerate() {
        control.check()?;
        if matches!(value, Value::Null) {
            counts.nulls += 1;
            continue;
        }
        width = width
            .checked_add(datum_width(value, ty, &control)?)
            .ok_or_else(overflow)?;
        // A type without equality uses the minimal statistics algorithm.
        // Only its width and null fraction contribute to the distribution.
        if !equality {
            continue;
        }
        if !limits::accepts_with_control(value, &control)? {
            counts.omitted += 1;
            continue;
        }
        counts.comparable += u64::from(is_comparable(value, counts.ordered));
        rows.push_copy((i, rows.len()))?;
    }
    counts.total_width = Some(width);
    if !equality {
        let row_count = values.len() as u64;
        let stats = ColumnStats {
            row_count,
            null_count: counts.nulls,
            avg_width: super::distribution::compute_avg_width(row_count, counts),
            pg_stadistinct: Some(0.0),
            ..ColumnStats::default()
        };
        return Ok(ExpressionStatistics {
            distribution: control.finish(stats, control.empty_reservation())?,
            correlation: None,
        });
    }
    sort_by(rows.as_mut_slice(), &control, &|(left, a), (right, b)| {
        Ok(order
            .compare(&values[*left], &values[*right], &control)?
            .then(a.cmp(b)))
    })?;
    let correlation = if counts.ordered && rows.len() > 1 {
        // PostgreSQL ranks only the retained, non-null sample and breaks
        // equal-value ties by the original position among those rows.
        let n = rows.len() as f64;
        let sum = n * (n - 1.) / 2.;
        let squares = n * (n - 1.) * (2. * n - 1.) / 6.;
        let mut product = 0.;
        for (rank, &(_, position)) in rows.iter().enumerate() {
            control.check()?;
            product += rank as f64 * position as f64;
        }
        Some(((n * product - sum * sum) / (n * squares - sum * sum)) as f32)
    } else {
        None
    };
    let replay = || rows.iter().map(|&(i, _)| Ok((0, values[i].clone())));
    let mut result = None;
    fold_statistics_with_passes(
        values.len() as u64,
        [((), counts)],
        replay(),
        Some(|| Ok(replay())),
        DistributionLimits {
            order,
            histogram_values: target.checked_add(1).ok_or_else(overflow)?,
            mcv_values: target,
        },
        control,
        |(), stats| {
            result = Some(stats);
            Ok(())
        },
    )?;
    Ok(ExpressionStatistics {
        distribution: result.expect("one expression distribution"),
        correlation,
    })
}
