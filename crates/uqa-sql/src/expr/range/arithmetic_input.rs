//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Select range arithmetic from the admitted SQL type before generic arithmetic decodes text or a physical datum.

use super::{
    multirange_arithmetic_with_operations, range_arithmetic_with_operations, Produced,
    ProductionControl, RangeArithmetic, RangeComparisonValue, RangeSemantics, Result, SQLError,
    Value,
};
use crate::{ast::BinaryOp, catalog::type_metadata, expr::EngineHook, ColumnType};

pub(in crate::expr) fn eval_range_arithmetic(
    op: BinaryOp,
    left: &Value,
    right: &Value,
    engine: Option<&dyn EngineHook>,
    control: &ProductionControl<'_>,
    mut operand_type: impl FnMut(usize) -> Result<Option<Produced<ColumnType>>>,
) -> Result<Option<Produced<Value>>> {
    let Some(op) = RangeArithmetic::for_operator(op) else {
        return Ok(None);
    };
    control.check()?;
    let catalog = engine.and_then(EngineHook::enum_labels);
    let mut selected = None;
    for value in [left, right] {
        if matches!(value, Value::Datum(_)) {
            let Some(oid) = RangeComparisonValue::physical_oid(value, catalog)? else {
                return Ok(None);
            };
            selected.get_or_insert(oid);
        }
    }
    if selected.is_none() {
        for index in 0..2 {
            selected = operand_type(index)?
                .as_deref()
                .and_then(super::range_type_oid);
            if selected.is_some() {
                break;
            }
        }
    }
    let Some(oid) = selected else {
        return Ok(None);
    };
    let Some(ty) = type_metadata::builtin_scalar_type(oid) else {
        return engine
            .ok_or_else(|| SQLError::Internal(format!("cache lookup failed for range type {oid}")))?
            .range_arithmetic(oid, op, left, right, control)
            .map(Some);
    };
    let read = |value| RangeComparisonValue::from_type_with_control(value, ty, catalog, control);
    let result = match (read(left)?, read(right)?) {
        (Some(RangeComparisonValue::Range(left)), Some(RangeComparisonValue::Range(right))) => {
            let ops = RangeSemantics::native(left.subtype());
            let endpoint = left.subtype().scalar_type();
            let result = range_arithmetic_with_operations(op, left, right, ops, control)?;
            super::datum::range_datum(&result, oid, &endpoint, None, control)?
        }
        (
            Some(RangeComparisonValue::Multirange(left)),
            Some(RangeComparisonValue::Multirange(right)),
        ) => {
            let ops = RangeSemantics::native(*left.identity());
            let endpoint = left.identity().scalar_type();
            let result = multirange_arithmetic_with_operations(op, left, right, ops, control)?;
            super::datum::multirange_datum(&result, oid, &endpoint, None, control)?
        }
        _ => {
            return Err(SQLError::Internal(
                "inconsistent range operator operands".into(),
            ))
        }
    };
    Ok(Some(result))
}
