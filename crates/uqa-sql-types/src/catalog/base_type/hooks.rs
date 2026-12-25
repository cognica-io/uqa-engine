//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exact signatures of optional type support procedures.

use crate::{
    ast::ExpressionPseudoType,
    catalog::type_metadata::{pg_type_array_oid, pg_type_oid, INTERNAL_OID},
    ColumnType,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaseTypeHook {
    ModifierInput,
    ModifierOutput,
    Analyze,
    Subscript,
}

impl BaseTypeHook {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ModifierInput => "typmod_in",
            Self::ModifierOutput => "typmod_out",
            Self::Analyze => "type analyze",
            Self::Subscript => "type subscripting",
        }
    }

    /// The pair contains the single parameter OID followed by the result OID.
    #[must_use]
    pub fn signature(self) -> (i64, i64) {
        let cstring = ColumnType::Pseudo(ExpressionPseudoType::CString);
        match self {
            Self::ModifierInput => (
                pg_type_array_oid(&cstring),
                pg_type_oid(&ColumnType::Integer),
            ),
            Self::ModifierOutput => (pg_type_oid(&ColumnType::Integer), pg_type_oid(&cstring)),
            Self::Analyze => (INTERNAL_OID, pg_type_oid(&ColumnType::Boolean)),
            Self::Subscript => (INTERNAL_OID, INTERNAL_OID),
        }
    }
}
