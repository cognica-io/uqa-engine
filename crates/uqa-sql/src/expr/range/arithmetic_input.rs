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

#[must_use]
pub fn range_arithmetic_type_oid(ty: &ColumnType) -> Option<u32> {
    match ty {
        ColumnType::Range(_) | ColumnType::Multirange(_) => {
            Some(type_metadata::pg_type_oid(ty) as u32)
        }
        ColumnType::DeclaredRange(reference) | ColumnType::DeclaredMultirange(reference) => {
            Some(reference.oid)
        }
        ColumnType::Domain { base, .. } => range_arithmetic_type_oid(base),
        _ => None,
    }
}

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
    for (index, value) in [left, right].into_iter().enumerate() {
        let physical = if let Value::Datum(datum) = value {
            match type_metadata::builtin_scalar_type(datum.type_oid()) {
                Some(ty) => range_arithmetic_type_oid(ty),
                None => RangeComparisonValue::declared_physical_oid(value, catalog)?,
            }
        } else {
            None
        };
        let oid = match physical {
            Some(oid) => oid,
            None => match operand_type(index)?
                .as_deref()
                .and_then(range_arithmetic_type_oid)
            {
                Some(oid) => oid,
                None => continue,
            },
        };
        let Some(ty) = type_metadata::builtin_scalar_type(oid) else {
            return engine
                .ok_or_else(|| {
                    SQLError::Internal(format!("cache lookup failed for range type {oid}"))
                })?
                .range_arithmetic(oid, op, left, right, control)
                .map(Some);
        };
        let read =
            |value| RangeComparisonValue::from_type_with_control(value, ty, catalog, control);
        let text = match (read(left)?, read(right)?) {
            (Some(RangeComparisonValue::Range(left)), Some(RangeComparisonValue::Range(right))) => {
                let ops = RangeSemantics::native(left.subtype());
                range_arithmetic_with_operations(op, left, right, ops, control)?
                    .to_text_with_control(control)?
            }
            (
                Some(RangeComparisonValue::Multirange(left)),
                Some(RangeComparisonValue::Multirange(right)),
            ) => {
                let ops = RangeSemantics::native(*left.identity());
                multirange_arithmetic_with_operations(op, left, right, ops, control)?
                    .to_text_with_control(control)?
            }
            _ => {
                return Err(SQLError::Internal(
                    "inconsistent range operator operands".into(),
                ))
            }
        };
        let (text, memory) = text.into_parts();
        return Ok(Some(control.finish(Value::Str(text), memory)?));
    }
    Ok(None)
}
