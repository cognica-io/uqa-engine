//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Admission shared by ROW input analysis and catalog-node construction.

use crate::{ColumnType, SQLError};

/// A row sublink pairs each left field with one visible output of the analyzed SELECT.
pub fn validate_subquery_width(left: usize, outputs: usize) -> Result<(), SQLError> {
    match outputs.cmp(&left) {
        std::cmp::Ordering::Less => Err(SQLError::Parse("subquery has too few columns".into())),
        std::cmp::Ordering::Greater => Err(SQLError::Parse("subquery has too many columns".into())),
        std::cmp::Ordering::Equal => validate_width(left, outputs, false),
    }
}

pub(crate) fn validate_width(left: usize, right: usize, allow_empty: bool) -> Result<(), SQLError> {
    if left != right {
        return Err(SQLError::Routine {
            sqlstate: "42601".into(),
            message: "unequal number of entries in row expressions".into(),
        });
    }
    if left == 0 && !allow_empty {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "cannot compare rows of zero length".into(),
        });
    }
    Ok(())
}

pub(crate) fn require_boolean(ty: &ColumnType) -> Result<(), SQLError> {
    if *ty == ColumnType::Boolean {
        Ok(())
    } else {
        Err(SQLError::Routine {
            sqlstate: "42804".into(),
            message: format!(
                "row comparison operator must yield type boolean, not type {}",
                ty.sql_name()
            ),
        })
    }
}

pub(crate) struct RowInterpretation {
    pub(crate) strategy: i64,
    pub(crate) operator: crate::ast::ComparisonOperator,
}

pub(crate) fn interpretation(
    operator_name: &str,
    interpretations: &[Vec<(i64, i64)>],
) -> Result<RowInterpretation, SQLError> {
    use crate::ast::ComparisonOperator as Op;
    use pg_query::protobuf::CompareType as Kind;
    // PostgreSQL selects the lowest common btree strategy. The protobuf enum reserves a tag before the native enum.
    [
        (Kind::CompareLt, Op::Less),
        (Kind::CompareLe, Op::LessEqual),
        (Kind::CompareEq, Op::Equal),
        (Kind::CompareGe, Op::GreaterEqual),
        (Kind::CompareGt, Op::Greater),
        (Kind::CompareNe, Op::NotEqual),
    ]
    .into_iter()
    .map(|(kind, operator)| RowInterpretation {
        strategy: i64::from(kind as i32 - Kind::CompareInvalid as i32),
        operator,
    })
    .find(|comparison| {
        interpretations.iter().all(|options| {
            options
                .iter()
                .any(|(candidate, _)| *candidate == comparison.strategy)
        })
    })
    .ok_or_else(|| SQLError::Diagnostic {
        sqlstate: "0A000".into(),
        message: format!(
            "could not determine interpretation of row comparison operator {operator_name}"
        ),
        detail: None,
        hint: Some(
            "Row comparison operators must be associated with btree operator families.".into(),
        ),
    })
}
