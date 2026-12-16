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
    /// The argument and result outside the host domain are fixed by the operation.
    #[must_use]
    pub fn transport_oid(self) -> i64 {
        match self {
            Self::Input | Self::Output => {
                pg_type_oid(&ColumnType::Pseudo(ExpressionPseudoType::CString))
            }
            Self::Receive => INTERNAL_OID,
            Self::Send => pg_type_oid(&ColumnType::Bytea),
        }
    }

    #[must_use]
    pub const fn produces_value(self) -> bool {
        matches!(self, Self::Input | Self::Receive)
    }

    /// Text and binary input may additionally accept the type I/O parameter and typmod.
    #[must_use]
    pub fn input_parameters(self) -> Option<[i64; 2]> {
        self.produces_value().then(|| {
            [
                pg_type_oid(&ColumnType::Oid),
                pg_type_oid(&ColumnType::Integer),
            ]
        })
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
            Self::Receive => "receive",
            Self::Send => "send",
        }
    }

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
        let valid_extra = match (extra, self.input_parameters()) {
            ([], _) => true,
            ([parameter, modifier], Some([oid, integer])) => {
                parameter_oid(parameter)? == oid && parameter_oid(modifier)? == integer
            }
            _ => false,
        };
        let (domain, transport) = if self.produces_value() {
            (result.as_str(), first.type_name.as_str())
        } else {
            (first.type_name.as_str(), result.as_str())
        };
        if !valid_extra
            || routine_type_oid_with_control(transport, control)? != self.transport_oid()
        {
            return Err(mismatch());
        }
        Ok(domain)
    }
}
