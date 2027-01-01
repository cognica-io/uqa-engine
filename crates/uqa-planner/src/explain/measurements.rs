//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Render measurements from executed native boundaries independently of summary timing.

use super::properties::{Object, Property};
use std::fmt::Write as _;
use uqa_core::memory::ProductionString;
use uqa_sql::{result::explain::ExplainNodeMetrics, SQLError};

pub(super) fn properties(
    plan: &mut Object<'_, '_>,
    metrics: ExplainNodeMetrics,
    timing: bool,
) -> Result<(), SQLError> {
    let rows = if metrics.loops == 0 {
        Property::Unsigned(0)
    } else if metrics.rows.is_multiple_of(metrics.loops) {
        Property::Unsigned(metrics.rows / metrics.loops)
    } else {
        Property::Float(metrics.rows as f64 / metrics.loops as f64)
    };
    plan.insert("Actual Rows", rows)?;
    plan.insert("Actual Loops", Property::Unsigned(metrics.loops))?;
    filter_properties(plan, metrics)?;
    if timing {
        plan.insert(
            "Actual Startup Time",
            Property::Float(milliseconds(metrics.startup, metrics.loops)),
        )?;
        plan.insert(
            "Actual Total Time",
            Property::Float(milliseconds(metrics.total, metrics.loops)),
        )?;
    }
    Ok(())
}

pub(super) fn append_text(
    text: &mut ProductionString<'_>,
    metrics: ExplainNodeMetrics,
    timing: bool,
) -> Result<(), SQLError> {
    append_at(text, metrics, timing, 0)
}

pub(super) fn append_at(
    text: &mut ProductionString<'_>,
    metrics: ExplainNodeMetrics,
    timing: bool,
    depth: usize,
) -> Result<(), SQLError> {
    use super::scans::indent;
    if metrics.loops == 0 {
        indent(text, depth)?;
        text.push_str("(never executed)")?;
    }
    let rows = if metrics.loops == 0 {
        0.0
    } else {
        metrics.rows as f64 / metrics.loops as f64
    };
    indent(text, depth)?;
    let _ = write!(text, "actual_rows={rows:.2}");
    indent(text, depth)?;
    let _ = write!(text, "actual_loops={}", metrics.loops);
    append_filter(text, metrics, depth)?;
    if timing {
        indent(text, depth)?;
        let _ = write!(
            text,
            "actual_time_ms={:.3}..{:.3}",
            milliseconds(metrics.startup, metrics.loops),
            milliseconds(metrics.total, metrics.loops)
        );
    }
    Ok(())
}

pub(super) fn filter_properties(
    plan: &mut Object<'_, '_>,
    metrics: ExplainNodeMetrics,
) -> Result<(), SQLError> {
    if let Some(rejected) = metrics.rows_removed_by_filter {
        plan.insert(
            "Rows Removed by Filter",
            Property::Unsigned(removed_per_loop(rejected, metrics.loops)),
        )?;
    }
    Ok(())
}

pub(super) fn append_filter(
    text: &mut ProductionString<'_>,
    metrics: ExplainNodeMetrics,
    depth: usize,
) -> Result<(), SQLError> {
    use super::scans::indent;
    if let Some(removed) = metrics.rows_removed_by_filter.filter(|n| *n != 0) {
        indent(text, depth)?;
        let _ = write!(
            text,
            "Rows Removed by Filter: {}",
            removed_per_loop(removed, metrics.loops)
        );
    }
    Ok(())
}

fn removed_per_loop(removed: u64, loops: u64) -> u64 {
    let Some(mean) = removed.checked_div(loops) else {
        return 0;
    };
    let remainder = removed % loops;
    mean + u64::from(
        remainder > loops - remainder
            || (remainder == loops - remainder && !mean.is_multiple_of(2)),
    )
}

fn milliseconds(elapsed: std::time::Duration, loops: u64) -> f64 {
    if loops == 0 {
        0.0
    } else {
        elapsed.as_secs_f64() * 1_000.0 / loops as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_core::memory::ProductionControl;
    use uqa_sql::explain::ExplainFormat;

    #[test]
    fn filter_counts_round_halfway_per_loop_means_to_even_without_losing_integer_precision() {
        for (count, loops, expected) in [
            (0, 0, 0),
            (0, 1, 0),
            (1, 2, 0),
            (3, 2, 2),
            (5, 2, 2),
            (5, 3, 2),
            (u64::MAX, 1, u64::MAX),
            (u64::MAX, 2, 1 << 63),
        ] {
            assert_eq!(removed_per_loop(count, loops), expected);
        }
    }

    #[test]
    fn node_fields_average_completed_loops_and_obey_timing_in_every_format() {
        let control = ProductionControl::uncontrolled();
        for timing in [false, true] {
            for loops in [0, 2] {
                let metrics = ExplainNodeMetrics {
                    rows: 3,
                    rows_removed_by_filter: None,
                    loops,
                    startup: std::time::Duration::from_millis(4),
                    total: std::time::Duration::from_millis(10),
                };
                let mut object = Object::new(control);
                properties(&mut object, metrics, timing).unwrap();
                let object = object.finish().unwrap();
                for format in [ExplainFormat::Json, ExplainFormat::XML, ExplainFormat::Yaml] {
                    let text =
                        super::super::formats::render(&object, format, None, control).unwrap();
                    let key = if format == ExplainFormat::XML {
                        "Actual-Startup-Time"
                    } else {
                        "Actual Startup Time"
                    };
                    assert_eq!(text.contains(key), timing, "{format:?}: {}", text.as_str());
                    if format == ExplainFormat::Json {
                        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
                        assert_eq!(value[0]["Actual Loops"], loops);
                        assert_eq!(
                            value[0]["Actual Rows"].as_f64(),
                            Some(if loops == 0 { 0.0 } else { 1.5 })
                        );
                        if timing {
                            assert_eq!(
                                value[0]["Actual Startup Time"].as_f64(),
                                Some(if loops == 0 { 0.0 } else { 2.0 })
                            );
                            assert_eq!(
                                value[0]["Actual Total Time"].as_f64(),
                                Some(if loops == 0 { 0.0 } else { 5.0 })
                            );
                        }
                    }
                }
                let mut text = ProductionString::new(control);
                append_text(&mut text, metrics, timing).unwrap();
                let text = text.finish().unwrap();
                assert_eq!(text.contains("actual_time_ms="), timing);
                assert_eq!(text.contains("never executed"), loops == 0);
                assert!(text.contains(&format!("actual_loops={loops}")));
                assert!(text.contains(if loops == 0 {
                    "actual_rows=0.00"
                } else {
                    "actual_rows=1.50"
                }));
            }
        }
    }
}
