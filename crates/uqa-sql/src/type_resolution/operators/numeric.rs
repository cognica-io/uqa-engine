//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Numeric operator signatures are independent of ordinary function overloads.

use crate::ast::{ColumnType, FunctionBinding, NumericOperator};
use crate::{schema::ScalarTypeSchema, FunctionTypeResolver, SQLError, SQLParam, ScalarExpr};

#[derive(Debug)]
pub struct NumericOperatorTypes {
    pub arguments: Vec<ColumnType>,
    pub result: ColumnType,
    pub oid: i64,
    pub function_oid: i64,
}

pub(in crate::type_resolution) fn bind_call(
    operator: NumericOperator,
    binding: &mut FunctionBinding,
    arguments: &[ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: Option<&dyn FunctionTypeResolver>,
) {
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    let mut infer = |argument: &ScalarExpr| {
        crate::common_context_expression_type(argument, schema, params, resolver)?
            .map(|ty| {
                control
                    .finish(ty, control.empty_reservation())
                    .map_err(Into::into)
            })
            .transpose()
    };
    // This legacy best-effort API leaves inference failures deferred, including errors returned by a custom resolver. The controlled entry propagates resource failures to its caller.
    let _ = bind_call_in_place_with_control(
        operator, binding, arguments, &mut None, &mut infer, &control,
    );
}

mod binding;
mod owned;
pub(in crate::type_resolution) use binding::bind_call_in_place_with_control;
pub(in crate::type_resolution) use owned::bind_owned_call;

mod production;
pub use production::numeric_operator_types_with_control;

/// Select a built-in operator using its operands, without consulting the SQL routine namespace.
pub fn numeric_operator_types(
    operator: NumericOperator,
    arguments: &[Option<ColumnType>],
) -> Result<NumericOperatorTypes, SQLError> {
    numeric_operator_types_with_control(
        operator,
        arguments,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .map(|selected| {
        selected
            .into_uncontrolled()
            .expect("ordinary operator selection has no reservation")
    })
}
