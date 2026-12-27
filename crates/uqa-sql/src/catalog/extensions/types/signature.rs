//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! I/O declarations select a type by the identity in the signature. The
//! exported operation determines which argument carries the native value.

use super::TypeFunction;
use crate::{
    ast::{CreateFunction, FunctionParam, FunctionParamMode, FunctionReturns},
    catalog::type_metadata::routine_type_oid_with_control,
    SQLError,
};
use uqa_core::memory::ProductionControl;

impl uqa_sql_types::catalog::extensions::TypeDeclaration for CreateFunction {
    fn declared_type(
        &self,
        operation: TypeFunction,
        control: &ProductionControl<'_>,
    ) -> Result<&str, SQLError> {
        let function = self;
        let mismatch = || SQLError::Routine {
            sqlstate: "42P13".into(),
            message: format!(
                "function {} does not have the required type I/O signature",
                function.name
            ),
        };
        let FunctionReturns::Scalar { type_name: result } = &function.returns else {
            return Err(mismatch());
        };
        if function.is_procedure
            || function
                .params
                .iter()
                .any(|p| p.mode != FunctionParamMode::In)
        {
            return Err(mismatch());
        }
        let Some((first, extra)) = function.params.split_first() else {
            return Err(mismatch());
        };
        let parameter_oid =
            |p: &FunctionParam| routine_type_oid_with_control(&p.type_name, control);
        let valid_extra = match (extra, operation.input_parameters()) {
            ([], _) => true,
            ([parameter, modifier], Some([oid, integer])) => {
                parameter_oid(parameter)? == oid && parameter_oid(modifier)? == integer
            }
            _ => false,
        };
        let (domain, transport) = if operation.produces_value() {
            (result.as_str(), first.type_name.as_str())
        } else {
            (first.type_name.as_str(), result.as_str())
        };
        if !valid_extra
            || routine_type_oid_with_control(transport, control)? != operation.transport_oid()
        {
            return Err(mismatch());
        }
        Ok(domain)
    }
}
