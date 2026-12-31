//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Indexed predicate selectivity from MCV and histogram statistics.

use super::{
    histogram_range_selectivity, value_as_f64, BinaryOp, CardinalityEstimator, ColumnStats,
    Predicate, Value,
};

impl CardinalityEstimator {
    // -----------------------------------------------------------------
    // Filter selectivity (operator-tree surface)
    // -----------------------------------------------------------------

    pub fn filter_selectivity(&self, field: &str, predicate: &Predicate, _n: f64) -> f64 {
        let Some(cs) = self.column_stats.get(field) else {
            return 0.5;
        };
        let selectivity = match predicate {
            Predicate::Equals(target) => cs.equality_selectivity_for(target),
            Predicate::NotEquals(Value::Null) => 0.0,
            Predicate::NotEquals(target) => {
                cs.non_null_fraction() - cs.equality_selectivity_for(target)
            }
            Predicate::InSet(values) => values
                .iter()
                .map(|v| cs.equality_selectivity_for(v))
                .sum::<f64>()
                .min(1.0),
            Predicate::Between { low, high } => interval(cs, low, true, high, true),
            Predicate::Range { low, high } => interval(
                cs,
                low.value(),
                low.is_inclusive(),
                high.value(),
                high.is_inclusive(),
            ),
            Predicate::GreaterThan(value) => tail(cs, BinaryOp::Greater, value),
            Predicate::GreaterThanOrEqual(value) => tail(cs, BinaryOp::GreaterEqual, value),
            Predicate::LessThan(value) => tail(cs, BinaryOp::Less, value),
            Predicate::LessThanOrEqual(value) => tail(cs, BinaryOp::LessEqual, value),
            Predicate::IsNull => {
                let rows = cs.effective_distribution_row_count();
                if rows > 0 {
                    cs.null_count as f64 / rows as f64
                } else {
                    0.05
                }
            }
            Predicate::IsNotNull => {
                let rows = cs.effective_distribution_row_count();
                let null_frac = if rows > 0 {
                    cs.null_count as f64 / rows as f64
                } else {
                    0.05
                };
                1.0 - null_frac
            }
        };

        selectivity.clamp(0.0, 1.0)
    }
}

fn interval(
    cs: &ColumnStats,
    low: &Value,
    left_closed: bool,
    high: &Value,
    right_closed: bool,
) -> f64 {
    let left = if left_closed {
        BinaryOp::GreaterEqual
    } else {
        BinaryOp::Greater
    };
    let right = if right_closed {
        BinaryOp::LessEqual
    } else {
        BinaryOp::Less
    };
    match (estimate(cs, left, low), estimate(cs, right, high)) {
        (Some(after), Some(before)) => (after + before - cs.non_null_fraction()).max(0.0),
        _ => 0.25,
    }
}

fn tail(cs: &ColumnStats, op: BinaryOp, value: &Value) -> f64 {
    estimate(cs, op, value).unwrap_or(super::INEQUALITY_SELECTIVITY)
}

fn estimate(cs: &ColumnStats, op: BinaryOp, value: &Value) -> Option<f64> {
    histogram_range_selectivity(cs, op, value, false).or_else(|| {
        let min = value_as_f64(cs.min_value.as_ref()?)?;
        let max = value_as_f64(cs.max_value.as_ref()?)?;
        let v = value_as_f64(value)?;
        if max <= min {
            return None;
        }
        let fraction = ((v - min) / (max - min)).clamp(0.0, 1.0);
        let mass = if matches!(op, BinaryOp::Greater | BinaryOp::GreaterEqual) {
            1.0 - fraction
        } else {
            fraction
        };
        Some(cs.non_null_fraction() * mass)
    })
}
