//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Select range arithmetic from the admitted SQL type before generic arithmetic decodes text or a physical datum.

use super::{
    multirange_arithmetic_with_operations, range_arithmetic_with_operations, CanonicalMultirange,
    CanonicalRange, Produced, ProductionControl, RangeArithmetic, RangeComparisonValue,
    RangeSemantics, Result, SQLError, Value,
};
use crate::{ast::BinaryOp, catalog::type_metadata, expr::EngineHook, ColumnType};

/// Decoded operands retain their endpoint values and memory reservations for catalog support.
pub enum DeclaredRangeOperands {
    Ranges(Produced<CanonicalRange<u32>>, Produced<CanonicalRange<u32>>),
    Multiranges(
        Produced<CanonicalMultirange<u32>>,
        Produced<CanonicalMultirange<u32>>,
    ),
}

impl DeclaredRangeOperands {
    /// Both container kinds select support by the stored member range type.
    #[must_use]
    pub fn range_oid(&self) -> u32 {
        match self {
            Self::Ranges(left, _) => *left.identity(),
            Self::Multiranges(left, _) => *left.identity(),
        }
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
    let read =
        |value| RangeComparisonValue::from_declared_with_control(value, oid, catalog, control);
    let declared = |operands: DeclaredRangeOperands| {
        engine
            .ok_or_else(|| {
                SQLError::Internal(format!(
                    "cache lookup failed for range type {}",
                    operands.range_oid()
                ))
            })?
            .range_arithmetic(op, operands, control)
    };
    use RangeComparisonValue::{DeclaredMultirange, DeclaredRange, Multirange, Range};
    let (Some(left_range), Some(right_range)) = (read(left)?, read(right)?) else {
        return Err(SQLError::Internal(
            "inconsistent range operator operands".into(),
        ));
    };
    let inputs = super::datum::arithmetic_inputs(
        op,
        (left, left_range),
        (right, right_range),
        catalog,
        control,
    )?;
    use super::datum::ArithmeticInputs::{Pair, Result as Immediate};
    let result = match inputs {
        Immediate(result) => result,
        Pair(Range(left), Range(right)) => {
            let ops = RangeSemantics::native(left.subtype());
            let result = range_arithmetic_with_operations(op, left, right, ops, control)?;
            let subtype = result.subtype();
            let stored_oid = type_metadata::pg_type_oid(&ColumnType::Range(subtype)) as u32;
            super::datum::range_datum(&result, stored_oid, &subtype.scalar_type(), None, control)?
        }
        Pair(Multirange(left), Multirange(right)) => {
            let ops = RangeSemantics::native(*left.identity());
            let result = multirange_arithmetic_with_operations(op, left, right, ops, control)?;
            let subtype = *result.identity();
            let stored_oid = type_metadata::pg_type_oid(&ColumnType::Multirange(subtype)) as u32;
            super::datum::multirange_datum(
                &result,
                stored_oid,
                &subtype.scalar_type(),
                None,
                control,
            )?
        }
        Pair(DeclaredRange(left), DeclaredRange(right)) => {
            declared(DeclaredRangeOperands::Ranges(left, right))?
        }
        Pair(DeclaredMultirange(left), DeclaredMultirange(right)) => {
            declared(DeclaredRangeOperands::Multiranges(left, right))?
        }
        Pair(Multirange(_) | DeclaredMultirange(_), _) => {
            return Err(super::algebra::mismatched_types(true));
        }
        _ => return Err(super::algebra::mismatched_types(false)),
    };
    // Field selection can change the SQL type of a retained value. Its result has the
    // operator's selected type and the physical range identity used to encode its bounds.
    if let Value::Datum(datum) = &*result {
        if datum.type_oid() != oid {
            let value = Value::Datum(datum.field(oid, datum.offset()));
            let (_, memory) = result.into_parts();
            return Ok(Some(control.finish(value, memory)?));
        }
    }
    Ok(Some(result))
}
