//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Type support routines call the scalar input, result encoders and SQL equality used by their owning types.

use crate::{
    ast::TypeSupportOperation,
    catalog::type_metadata::builtin_scalar_type,
    expr::{
        cast_value_from_with_control, compare_with_control, eval_comparison_truth_with_control,
        SQLValueCatalog,
    },
    result::{
        format_postgres_binary_with_catalog_and_control,
        format_postgres_text_with_catalog_and_control,
    },
    SQLError,
};
use uqa_core::{
    memory::{Produced, ProductionControl},
    Value,
};

pub(super) fn evaluate(
    operation: TypeSupportOperation,
    type_oid: u32,
    arguments: &[Value],
    catalog: Option<&dyn SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    control.check()?;
    let ty = builtin_scalar_type(type_oid)
        .ok_or_else(|| SQLError::Internal(format!("unknown type support OID {type_oid}")))?;
    if arguments.contains(&Value::Null) {
        return Ok(control.finish(Value::Null, control.empty_reservation())?);
    }
    if let (Some(predicate), [left, right]) = (operation.predicate(), arguments) {
        let truth = eval_comparison_truth_with_control(predicate.binary(), left, right, control)?;
        return Ok(control.finish(
            truth.map_or(Value::Null, Value::Bool),
            control.empty_reservation(),
        )?);
    }
    match (operation, arguments) {
        (TypeSupportOperation::Input, [value]) => {
            let name = ty.sql_name_with_control(control)?;
            cast_value_from_with_control(value, &name, None, control)
        }
        (TypeSupportOperation::Output, [value]) => {
            let (text, memory) =
                format_postgres_text_with_catalog_and_control(value, ty, catalog, control)?
                    .into_parts();
            Ok(control.finish(Value::Str(text), memory)?)
        }
        (TypeSupportOperation::Send, [value]) => {
            let (bytes, memory) =
                format_postgres_binary_with_catalog_and_control(value, ty, catalog, control)?
                    .into_parts();
            Ok(control.finish(Value::Bytes(bytes), memory)?)
        }
        (TypeSupportOperation::Compare, [left, right]) => {
            let ordering = compare_with_control(left, right, control)?;
            Ok(control.finish(
                Value::Int(i64::from(ordering as i8)),
                control.empty_reservation(),
            )?)
        }
        (TypeSupportOperation::Smaller | TypeSupportOperation::Larger, [left, right]) => {
            let ordering = compare_with_control(left, right, control)?;
            let take_left = if operation == TypeSupportOperation::Smaller {
                ordering.is_le()
            } else {
                ordering.is_ge()
            };
            Ok(control.copy_value(if take_left { left } else { right })?)
        }
        (TypeSupportOperation::FromNumeric, [value]) => {
            crate::expr::log_sequence_number::from_numeric(value, control)
        }
        (
            TypeSupportOperation::AddOffset
            | TypeSupportOperation::SubtractOffset
            | TypeSupportOperation::Difference,
            [left, right],
        ) => {
            let op = if operation == TypeSupportOperation::AddOffset {
                crate::ast::BinaryOp::Add
            } else {
                crate::ast::BinaryOp::Subtract
            };
            crate::expr::eval_binary_values_with_control(op, left, right, control)
        }
        (TypeSupportOperation::Hash, [value]) => {
            let hash = type_hash(ty, value, 0, control)?;
            Ok(control.finish(
                Value::Int(i64::from((hash as u32).cast_signed())),
                control.empty_reservation(),
            )?)
        }
        (TypeSupportOperation::ExtendedHash, [value, Value::Int(seed)]) => {
            let hash = type_hash(ty, value, seed.cast_unsigned(), control)?;
            Ok(control.finish(Value::Int(hash.cast_signed()), control.empty_reservation())?)
        }
        _ => Err(SQLError::Internal(
            "type support routine argument count".into(),
        )),
    }
}

/// Each ordinary hash is the low word of its extended hash with a zero seed.
fn type_hash(
    ty: &crate::ColumnType,
    value: &Value,
    seed: u64,
    control: &ProductionControl<'_>,
) -> Result<u64, SQLError> {
    use crate::ColumnType;
    match (ty, value) {
        (ColumnType::JSONB, _) => crate::expr::json::hash_jsonb_with_control(value, seed, control),
        (ColumnType::Numeric { .. }, _) => {
            let converted;
            let number = if let Value::Decimal(number) = value {
                number
            } else {
                converted = crate::expr::conversion::to_decimal_with_control(value, control)?;
                &*converted
            };
            crate::catalog::node_tree::hash_numeric_with_control(number, seed, control)
        }
        (ColumnType::LogSequenceNumber, Value::LogSequenceNumber(position)) => Ok(
            crate::expr::hashing::hash_int8_extended(position.0.cast_signed(), seed),
        ),
        (ColumnType::TupleIdentifier, Value::TupleIdentifier(tuple)) => {
            let bytes = crate::expr::tuple_identifier::datum_bytes(*tuple);
            Ok(crate::expr::hashing::hash_bytes_extended(&bytes, seed))
        }
        _ => Err(SQLError::Internal(
            "invalid input for selected hash type".into(),
        )),
    }
}
