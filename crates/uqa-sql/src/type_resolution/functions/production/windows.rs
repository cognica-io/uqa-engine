//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The dedicated window kernels use their declared results even when a
//! same-named aggregate callback handles calls without OVER.

use super::{
    builtin_function_type_with_control, copy, infer_types, inline, ColumnType, FunctionTypeCall,
    FunctionTypeResolver, InferType, Produced, ProductionControl, SQLError, SQLParam,
};
use crate::semantics::windows::BuiltinWindowFunction as Window;

pub(in crate::type_resolution) fn window_call_type(
    call: FunctionTypeCall<'_>,
    params: &[SQLParam],
    resolver: Option<&dyn FunctionTypeResolver>,
    infer: &mut InferType<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    let window = {
        let local =
            crate::semantics::builtin_function_dispatch_name_with_control(call.name, control)?;
        Window::from_dispatch_name(&local)
    };
    let Some(window) = window else {
        return builtin_function_type_with_control(call, &[], params, resolver, infer, control);
    };
    let args = crate::ir::scalar_call_arguments_with_control(call.args, control)?;
    let types = infer_types(args.iter().map(|argument| argument.value), infer, control)?;
    result_type(window, types.first().and_then(Option::as_ref), control)
}

pub(super) fn result_type(
    window: Window,
    first: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    match window {
        Window::RowNumber | Window::Rank | Window::DenseRank => {
            inline(ColumnType::BigInteger, control)
        }
        Window::PercentRank | Window::CumeDist => inline(ColumnType::DoublePrecision, control),
        Window::Ntile => inline(ColumnType::Integer, control),
        Window::Lag | Window::Lead | Window::FirstValue | Window::LastValue | Window::NthValue => {
            copy(first, control)
        }
    }
}
