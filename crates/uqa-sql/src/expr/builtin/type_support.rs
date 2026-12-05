//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Type support routines call the scalar input, result encoders and SQL equality used by their owning types.

use crate::{
    ast::TypeSupportOperation,
    catalog::type_metadata::builtin_scalar_type,
    expr::{cast_value_from_with_control, values_equal_with_control, SQLValueCatalog},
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
        (TypeSupportOperation::Equal, [left, right]) => {
            let equal = values_equal_with_control(left, right, control)?;
            Ok(control.finish(Value::Bool(equal), control.empty_reservation())?)
        }
        _ => Err(SQLError::Internal(
            "type support routine argument count".into(),
        )),
    }
}
