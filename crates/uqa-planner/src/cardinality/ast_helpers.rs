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
) -> Option<f64> {
    if !matches!(
        op,
        BinaryOp::Less | BinaryOp::LessEqual | BinaryOp::Greater | BinaryOp::GreaterEqual
    ) {
        return None;
    }
    let has_mcv =
        !stats.mcv_values.is_empty() && stats.mcv_values.len() == stats.mcv_frequencies.len();
    if stats.histogram.is_empty() {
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
            let cmp = compare_values(mcv, value);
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
    let hist_selectivity = if stats.histogram.is_empty() {
        0.0
    } else {
        let bucket_count = (stats.histogram.len().saturating_sub(1)).max(1) as f64;
        let frac = match stats
            .histogram
            .iter()
            .position(|b| compare_values(b, value).is_ge())
        {
            Some(position) => position as f64 / bucket_count,
            None => 1.0,
        };
        let s = match op {
            BinaryOp::Less | BinaryOp::LessEqual => frac,
            BinaryOp::Greater | BinaryOp::GreaterEqual => 1.0 - frac,
            _ => return None,
        };
        let remaining_mass = (stats.non_null_fraction() - mcv_total).max(0.0);
        s * remaining_mass
    };
    Some((mcv_match + hist_selectivity).clamp(0.0, 1.0))
}

pub(super) fn compare_values(a: &Value, b: &Value) -> std::cmp::Ordering {
    a.cmp(b)
}

pub(super) fn value_as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Int(i) => Some(*i as f64),
        Value::Float(f) => Some(*f),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}
