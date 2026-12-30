//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Where a set-returning call may appear, and the diagnostics `PostgreSQL` reports for one that may not.

use crate::SQLError;

const LATERAL_HINT: &str =
    "You might be able to move the set-returning function into a LATERAL FROM item.";

/// The kind of expression under analysis, as `PostgreSQL`'s `check_srf_call_placement` distinguishes them by `ParseExprKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetPlacement {
    /// A target list entry or another clause where a set-returning call expands the rows, including ORDER BY, DISTINCT ON and the single row of an INSERT or MERGE INSERT action.
    Expanding,
    GroupBy,
    FromSubquery,
    /// An argument of a function in FROM, which may not itself contain a set-returning call.
    FromFunction,
    JoinCondition,
    Where,
    Having,
    Filter,
    /// A window frame offset.
    WindowFrame(crate::ast::FrameMode),
    WindowDefinition,
    /// A single INSERT row may expand sets, while aggregate and window placement follow VALUES.
    SingleRow,
    /// An UPDATE source or target, including `ON CONFLICT DO UPDATE SET` and a MERGE UPDATE action.
    Update,
    Limit,
    Offset,
    Returning,
    /// A row of a multiple-row `VALUES` list, or of `VALUES` used as a query or in FROM.
    Values,
    MergeWhen,
    /// An `ON CONFLICT` inference expression.
    IndexExpression,
    /// An `ON CONFLICT` inference predicate.
    IndexPredicate,
    ExecuteParameter,
    TriggerWhen,
    CallArgument,
}

impl SetPlacement {
    /// Admit a set-returning call in this kind of expression; `nested` reports whether the call's own arguments contain one.
    pub fn admit(self, nested: bool) -> Result<(), SQLError> {
        match self {
            Self::Expanding
            | Self::GroupBy
            | Self::FromSubquery
            | Self::SingleRow
            | Self::WindowDefinition => return Ok(()),
            Self::FromFunction if nested => return Err(top_level_from()),
            Self::FromFunction => return Ok(()),
            _ => {}
        }
        Err(feature_not_supported(format!(
            "set-returning functions are not allowed in {}",
            self.clause()
        )))
    }

    /// Check the clause of the query that supplies the aggregate's arguments.
    pub(crate) fn admit_aggregate(self) -> Result<(), SQLError> {
        if matches!(
            self,
            Self::Expanding | Self::Having | Self::WindowDefinition
        ) {
            return Ok(());
        }
        Err(SQLError::Routine {
            sqlstate: "42803".into(),
            message: match self {
                Self::WindowFrame(mode) => format!(
                    "aggregate functions are not allowed in window {}",
                    mode.keyword()
                ),
                _ => format!("aggregate functions are not allowed in {}", self.clause()),
            },
        })
    }

    pub(crate) fn admit_window(self) -> Result<(), SQLError> {
        if self == Self::Expanding {
            return Ok(());
        }
        Err(SQLError::Routine {
            sqlstate: "42P20".into(),
            message: format!("window functions are not allowed in {}", self.clause()),
        })
    }

    pub(crate) fn clause(self) -> &'static str {
        match self {
            Self::Expanding => "SELECT",
            Self::GroupBy => "GROUP BY",
            Self::FromSubquery => "FROM clause of their own query level",
            Self::FromFunction => "functions in FROM",
            Self::JoinCondition => "JOIN conditions",
            Self::Where => "WHERE",
            Self::Having => "HAVING",
            Self::Filter => "FILTER",
            Self::WindowDefinition | Self::WindowFrame(_) => "window definitions",
            Self::Update => "UPDATE",
            Self::Limit => "LIMIT",
            Self::Offset => "OFFSET",
            Self::Returning => "RETURNING",
            Self::Values | Self::SingleRow => "VALUES",
            Self::MergeWhen => "MERGE WHEN conditions",
            Self::IndexExpression => "index expressions",
            Self::IndexPredicate => "index predicates",
            Self::ExecuteParameter => "EXECUTE parameters",
            Self::TriggerWhen => "trigger WHEN conditions",
            Self::CallArgument => "CALL arguments",
        }
    }
}

/// A set-returning call nested in a function in FROM.
pub fn top_level_from() -> SQLError {
    feature_not_supported("set-returning functions must appear at top level of FROM".into())
}

/// Restriction carried by a conditional expression when an operand returns a set.
pub(crate) fn conditional_set_restriction(
    name: &str,
    binding: Option<&crate::ast::FunctionBinding>,
) -> Option<&'static str> {
    use crate::ast::ConditionalExpression;
    (ConditionalExpression::for_call(name, binding) == Some(ConditionalExpression::Coalesce))
        .then_some("set-returning functions are not allowed in COALESCE")
}

/// A construct that evaluates its inputs conditionally or once per group or window, and so cannot contain a set-returning call: `CASE` and `COALESCE`, and the arguments of an aggregate or window function call.
pub fn conditional_set_error(message: &str) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "0A000".into(),
        message: message.into(),
        detail: None,
        hint: Some(LATERAL_HINT.into()),
    }
}

/// A set-valued operand of a construct that requires a single value, as `coerce_to_boolean` reports it.
pub fn set_argument_error(construct: &str) -> SQLError {
    datatype_mismatch(format!("argument of {construct} must not return a set"))
}

/// A row comparison, or the comparison of a subquery test expression, whose operator returns a set.
pub fn row_comparison_set_error() -> SQLError {
    datatype_mismatch("row comparison operator must not return a set".into())
}

/// A set-returning call reached an expression evaluated for one value, as `PostgreSQL`'s executor reports it when it initializes such an expression.
pub fn set_valued_call_error() -> SQLError {
    feature_not_supported("set-valued function called in context that cannot accept a set".into())
}

fn feature_not_supported(message: String) -> SQLError {
    SQLError::Routine {
        sqlstate: "0A000".into(),
        message,
    }
}

fn datatype_mismatch(message: String) -> SQLError {
    SQLError::Routine {
        sqlstate: "42804".into(),
        message,
    }
}
