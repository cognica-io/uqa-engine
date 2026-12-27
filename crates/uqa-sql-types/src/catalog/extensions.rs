//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use serde::{Deserialize, Serialize};
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum TypeFunction {
    Input,
    Output,
    Receive,
    Send,
}

use crate::{
    ast::ExpressionPseudoType,
    catalog::type_metadata::{pg_type_oid, INTERNAL_OID},
    ColumnType,
};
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

    pub fn declared_type<'a>(
        self,
        function: &'a impl TypeDeclaration,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<&'a str, crate::SQLError> {
        function.declared_type(self, control)
    }
}
pub trait TypeDeclaration {
    fn declared_type(
        &self,
        operation: TypeFunction,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<&str, crate::SQLError>;
}
