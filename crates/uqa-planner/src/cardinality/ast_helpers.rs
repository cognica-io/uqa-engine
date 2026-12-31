//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL-AST and scalar-value helpers for relational selectivity.

use super::{BinaryOp, ColumnStats, Expr, Value};

// ---------------------------------------------------------------------
// AST helpers (shared with `selectivity`)
// ---------------------------------------------------------------------

pub(super) fn column_of(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Column(c) => Some(c.as_str()),
        Expr::QualifiedColumn { column, .. } => Some(column.as_str()),
        _ => None,
    }
}

pub(super) fn literal_of(expr: &Expr) -> Option<&Value> {
    match expr {
        Expr::Literal(v) => Some(v),
        _ => None,
    }
}

pub(super) fn histogram_range_selectivity(
    stats: &ColumnStats,
    op: BinaryOp,
    value: &Value,
    column_on_right: bool,
) -> Option<f64> {
    let comparison = op.comparison()?;
    let op = if column_on_right {
        comparison.commuted()
    } else {
        comparison
    }
    .binary();
    if !matches!(
        op,
        BinaryOp::Less | BinaryOp::LessEqual | BinaryOp::Greater | BinaryOp::GreaterEqual
    ) {
        return None;
    }
    let has_mcv =
        !stats.mcv_values.is_empty() && stats.mcv_values.len() == stats.mcv_frequencies.len();
    if stats.histogram.len() < 2 {
        let complete_mcv = has_mcv
            && stats.distinct_count > 0
            && stats.distinct_count <= stats.mcv_values.len() as u64;
        if !complete_mcv {
            return None;
        }
    }
    let mut mcv_match = 0.0;
    let mut mcv_total = 0.0;
    if has_mcv {
        for (mcv, freq) in stats.mcv_values.iter().zip(stats.mcv_frequencies.iter()) {
            mcv_total += *freq;
            let cmp = mcv.cmp(value);
            let satisfied = match op {
                BinaryOp::Less => cmp.is_lt(),
                BinaryOp::LessEqual => cmp.is_le(),
                BinaryOp::Greater => cmp.is_gt(),
                BinaryOp::GreaterEqual => cmp.is_ge(),
                _ => false,
            };
            if satisfied {
                mcv_match += *freq;
            }
        }
    }
    let remaining = (stats.non_null_fraction() - mcv_total).max(0.0);
    let mass = if stats.histogram.len() < 2 {
        0.0
    } else {
        let upper = matches!(op, BinaryOp::Greater | BinaryOp::GreaterEqual);
        let inclusive = matches!(op, BinaryOp::LessEqual | BinaryOp::GreaterEqual);
        let distinct = stats
            .distinct_for_population(stats.effective_distribution_row_count())
            .saturating_sub(if has_mcv {
                stats.mcv_values.len() as u64
            } else {
                0
            });
        let below = histogram_rank(&stats.histogram, value, upper != inclusive, distinct);
        if upper {
            1.0 - below
        } else {
            below
        }
    };
    Some((mcv_match + mass * remaining).clamp(0.0, 1.0))
}

// PostgreSQL ineq_histogram_selectivity interpolates the cumulative mass
// through a bin. The first bin includes its left endpoint as well as its
// right endpoint. A strict lower tail excludes one equality mass.
fn histogram_rank(bounds: &[Value], value: &Value, include: bool, distinct: u64) -> f64 {
    let i = bounds.partition_point(|bound| {
        if include {
            bound <= value
        } else {
            bound < value
        }
    });
    if i == 0 {
        return 0.0;
    }
    if i == bounds.len() {
        return 1.0;
    }
    let equality = if distinct > 1 {
        1.0 / distinct as f64
    } else {
        0.0
    };
    let fraction = bin_fraction(&bounds[i - 1], value, &bounds[i]);
    let mut rank = ((i - 1) as f64 + fraction) / (bounds.len() - 1) as f64;
    if i == 1 {
        rank += equality * (1.0 - fraction);
    }
    if !include {
        rank -= equality;
    }
    rank.clamp(0.0, 1.0)
}

fn bin_fraction(low: &Value, value: &Value, high: &Value) -> f64 {
    if low == value {
        return 0.0;
    }
    if high == value {
        return 1.0;
    }
    let ratio = match (low, value, high) {
        (Value::Int(lo), Value::Int(v), Value::Int(hi)) => {
            (i128::from(*v) - i128::from(*lo)) as f64 / (i128::from(*hi) - i128::from(*lo)) as f64
        }
        _ => {
            let (Some(lo), Some(v), Some(hi)) =
                (value_as_f64(low), value_as_f64(value), value_as_f64(high))
            else {
                return 0.5;
            };
            (v - lo) / (hi - lo)
        }
    };
    if (0.0..=1.0).contains(&ratio) {
        ratio
    } else {
        0.5
    }
}

pub(super) fn value_as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Int(i) => Some(*i as f64),
        Value::Float(f) => Some(*f),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}
