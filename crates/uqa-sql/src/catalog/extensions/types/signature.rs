//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! I/O declarations select a type by the identity in the signature. The
//! exported operation determines which argument carries the native value.

use super::TypeFunction;
use crate::{
    ast::{
        CreateFunction, ExpressionPseudoType, FunctionParam, FunctionParamMode, FunctionReturns,
    },
    catalog::type_metadata::{pg_type_oid, routine_type_oid_with_control, INTERNAL_OID},
    ColumnType, SQLError,
};
use uqa_core::memory::ProductionControl;

impl TypeFunction {
    /// Return the declared host type after checking the SQL calling convention.
    /// `PostgreSQL` permits creating a C declaration before the type is defined.
    pub fn declared_type<'a>(
        self,
        function: &'a CreateFunction,
        control: &ProductionControl<'_>,
    ) -> Result<&'a str, SQLError> {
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
        let cstring = pg_type_oid(&ColumnType::Pseudo(ExpressionPseudoType::CString));
        match self {
            Self::Input | Self::Receive => {
                let expected = if self == Self::Input {
                    cstring
                } else {
                    INTERNAL_OID
                };
                let valid_extra = match extra {
                    [] => true,
                    [parameter, modifier] => {
                        parameter_oid(parameter)? == pg_type_oid(&ColumnType::Oid)
                            && parameter_oid(modifier)? == pg_type_oid(&ColumnType::Integer)
                    }
                    _ => false,
                };
                if !valid_extra || parameter_oid(first)? != expected {
                    return Err(mismatch());
                }
                Ok(result)
            }
            Self::Output | Self::Send => {
                let expected = if self == Self::Output {
                    cstring
                } else {
                    pg_type_oid(&ColumnType::Bytea)
                };
                if !extra.is_empty() || routine_type_oid_with_control(result, control)? != expected
                {
                    return Err(mismatch());
                }
                Ok(&first.type_name)
            }
        }
    }
}
