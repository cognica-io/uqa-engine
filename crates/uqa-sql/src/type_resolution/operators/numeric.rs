//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Numeric operator signatures are independent of ordinary function overloads.

use crate::ast::{ColumnType, FunctionBinding, NumericOperator};
use crate::{schema::ScalarTypeSchema, FunctionTypeResolver, SQLError, SQLParam, ScalarExpr};

use super::{resolution, UnaryOperatorCatalogEntry};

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

pub(super) fn prefix_by_oid(oid: i64) -> Option<UnaryOperatorCatalogEntry> {
    PREFIX_SIGNATURES
        .iter()
        .find_map(|&(name, ty, candidate, function_oid)| {
            (candidate == oid).then(|| UnaryOperatorCatalogEntry {
                name,
                operand_type: resolution::catalog_type(ty).expect("static prefix operator type"),
                oid,
                function_oid,
            })
        })
}

// Prefix numeric operators return their operand type.
const PREFIX_SIGNATURES: &[super::catalog::PrefixSignature] = &super::catalog::prefix_signatures([
    1889, 1877, 1883, 1919, 1920, 1917, 1918, 1916, 1921, 590, 595, 682, 773, 473, 1763, 596, 597,
]);
