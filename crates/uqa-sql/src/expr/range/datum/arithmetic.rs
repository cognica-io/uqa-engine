//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Multirange members have no type OID of their own. `PostgreSQL` uses the left container's member type for both nonempty operands. A union of an empty left operand and a right operand retains the right container.

use super::{
    catalog, comparison_with_type, multirange_datum, CanonicalMultirange, PhysicalRangeType,
    Produced, ProductionControl, RangeComparisonValue, SQLError, Value,
};
use crate::{
    catalog::type_metadata,
    expr::{datums, range::algebra::EmptyMultirangeResult, RangeArithmetic, SQLValueCatalog},
    ColumnType,
};

pub(in crate::expr::range) enum ArithmeticInputs {
    Pair(RangeComparisonValue, RangeComparisonValue),
    Result(Produced<Value>),
}

fn member_type(value: &RangeComparisonValue) -> Option<(u32, bool)> {
    match value {
        RangeComparisonValue::Multirange(ranges) => Some((
            type_metadata::pg_type_oid(&ColumnType::Range(*ranges.identity())) as u32,
            ranges.is_empty(),
        )),
        RangeComparisonValue::DeclaredMultirange(ranges) => {
            Some((*ranges.identity(), ranges.is_empty()))
        }
        _ => None,
    }
}

fn bytes<'a>(
    value: &'a Value,
    decoded: &RangeComparisonValue,
    control: &ProductionControl<'_>,
) -> Result<datums::Payload<'a>, SQLError> {
    match (value, decoded) {
        (Value::Datum(datum), _) => datums::payload(datum, control),
        (Value::Str(text), RangeComparisonValue::Multirange(ranges)) => {
            let ty = ColumnType::Multirange(*ranges.identity());
            Ok(datums::Payload::Owned(super::encode_with_control(
                text, &ty, control,
            )?))
        }
        _ => Err(SQLError::Internal(
            "missing admitted multirange value".into(),
        )),
    }
}

pub(in crate::expr::range) fn arithmetic_inputs(
    op: RangeArithmetic,
    left: (&Value, RangeComparisonValue),
    right: (&Value, RangeComparisonValue),
    catalog: Option<&dyn SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<ArithmeticInputs, SQLError> {
    let (Some((left_oid, left_empty)), Some((right_oid, right_empty))) =
        (member_type(&left.1), member_type(&right.1))
    else {
        return Ok(ArithmeticInputs::Pair(left.1, right.1));
    };
    if left_oid == right_oid {
        return Ok(ArithmeticInputs::Pair(left.1, right.1));
    }
    let physical = catalog::resolve_oid(left_oid, false, catalog)?;
    if let Some(result) = op.empty_multirange_result(left_empty, right_empty) {
        let retain = |(value, decoded): (&Value, RangeComparisonValue)| {
            let payload = bytes(value, &decoded, control)?;
            datums::copy_payload(super::word(payload.bytes())?, payload.bytes(), control)
        };
        let output = match result {
            EmptyMultirangeResult::Left => retain(left)?,
            EmptyMultirangeResult::Right => retain(right)?,
            EmptyMultirangeResult::EmptyLeftType => {
                let endpoint;
                let (oid, endpoint) = match physical {
                    PhysicalRangeType::Native(subtype) => {
                        endpoint = subtype.scalar_type();
                        (
                            type_metadata::pg_type_oid(&ColumnType::Multirange(subtype)) as u32,
                            &endpoint,
                        )
                    }
                    PhysicalRangeType::Declared(ref descriptor) => {
                        (descriptor.multirange_oid, &descriptor.endpoint)
                    }
                };
                let empty = CanonicalMultirange {
                    subtype: left_oid,
                    ranges: Vec::new(),
                };
                multirange_datum(&empty, oid, endpoint, None, control)?
            }
        };
        return Ok(ArithmeticInputs::Result(output));
    }
    let payload = bytes(right.0, &right.1, control)?;
    let right_members = comparison_with_type(payload.bytes(), true, physical, catalog, control)?;
    Ok(ArithmeticInputs::Pair(left.1, right_members))
}
