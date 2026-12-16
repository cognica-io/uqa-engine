//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Boolean contexts validate base types while retaining declared diagnostic names.

use crate::{ColumnType, FunctionTypeResolver, SQLError};

pub(crate) fn require_argument_type(
    ty: Option<&ColumnType>,
    context: &str,
    resolver: Option<&dyn FunctionTypeResolver>,
) -> Result<(), SQLError> {
    let Some(ty) = ty else { return Ok(()) };
    if matches!(super::base_type(ty), ColumnType::Boolean) {
        Ok(())
    } else {
        let name = resolver.map_or_else(|| Ok(ty.regtype_name()), |r| r.format_type_name(ty))?;
        Err(SQLError::Routine {
            sqlstate: "42804".into(),
            message: format!("argument of {context} must be type boolean, not type {name}"),
        })
    }
}

/// `PostgreSQL` diagnoses a non-boolean output at the syntax that requires the comparison.
pub(crate) fn require_comparison_result(
    ty: &ColumnType,
    dispatch: crate::ast::FunctionDispatch,
) -> Result<(), SQLError> {
    if matches!(super::base_type(ty), ColumnType::Boolean) {
        return Ok(());
    }
    Err(SQLError::Routine {
        sqlstate: "42804".into(),
        message: format!(
            "{} requires = operator to yield boolean",
            dispatch.label().to_ascii_uppercase()
        ),
    })
}

pub(crate) fn require_array_comparison(ty: &ColumnType) -> Result<(), SQLError> {
    if matches!(super::base_type(ty), ColumnType::Boolean) {
        return Ok(());
    }
    Err(SQLError::Routine {
        sqlstate: "42809".into(),
        message: "op ANY/ALL (array) requires operator to yield boolean".into(),
    })
}
