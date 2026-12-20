//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Apply live temporal settings only at SQL boundaries that can observe them.

use super::{temporal_input::TimeZoneScope, EngineHook, IntervalStyleScope};
use crate::error::Result;
use uqa_core::{memory::ProductionControl, TemporalValue, Value};

pub(crate) fn interval_scope(
    engine: Option<&dyn EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<Option<IntervalStyleScope>> {
    let Some(engine) = engine else {
        return Ok(None);
    };
    control.check()?;
    let Some(style) = engine.temporal_interval_style()? else {
        return Ok(None);
    };
    control.check()?;
    Ok(Some(IntervalStyleScope::enter(style)))
}

fn nested(value: &Value) -> bool {
    matches!(
        value,
        Value::Array(_)
            | Value::Row(_)
            | Value::Record(_)
            | Value::Datum(_)
            | Value::List(_)
            | Value::Map(_)
    )
}

pub(crate) fn output_can_contain_interval(value: &Value) -> bool {
    matches!(value, Value::Temporal(TemporalValue::Interval { .. })) || nested(value)
}

pub(crate) fn output_can_contain_instant(value: &Value) -> bool {
    matches!(value, Value::Temporal(TemporalValue::TimestampTz { .. })) || nested(value)
}

#[derive(Default)]
pub(crate) struct OutputScope {
    _interval: Option<IntervalStyleScope>,
    _zone: Option<TimeZoneScope>,
}

pub(crate) fn output_scope<'a>(
    values: impl Iterator<Item = &'a Value> + Clone,
    engine: Option<&dyn EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<OutputScope> {
    let mut values = values;
    Ok(OutputScope {
        _interval: if values.clone().any(output_can_contain_interval) {
            interval_scope(engine, control)?
        } else {
            None
        },
        _zone: if values.any(output_can_contain_instant) {
            TimeZoneScope::live(engine, control)?
        } else {
            None
        },
    })
}

pub(crate) fn call_scope(
    output: Option<crate::catalog::builtin_routines::ValueOutput>,
    arguments: &[(Option<String>, Value)],
    engine: Option<&dyn EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<OutputScope> {
    if super::enums::observes_output(output, arguments) {
        output_scope(arguments.iter().map(|(_, v)| v), engine, control)
    } else {
        Ok(OutputScope::default())
    }
}

#[cfg(test)]
mod tests;
