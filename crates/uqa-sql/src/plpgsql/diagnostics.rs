//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Original procedural statement locations and `PostgreSQL` statement-kind names.

use super::{PLpgSQLParseMode, PLpgSQLSource, PLpgSQLStmt};

impl PLpgSQLSource {
    /// SPI identifies the original embedded input unless a parser position already identifies it.
    pub fn error_context(&self, error: crate::SQLError) -> crate::SQLError {
        error
            .in_routine_source(&self.query, None)
            .with_statement_context(|| Some(self.context_description()))
    }

    #[must_use]
    pub fn context_description(&self) -> String {
        let kind = match self.mode {
            PLpgSQLParseMode::Expression => "PL/pgSQL expression",
            PLpgSQLParseMode::Assignment1
            | PLpgSQLParseMode::Assignment2
            | PLpgSQLParseMode::Assignment3 => "PL/pgSQL assignment",
            PLpgSQLParseMode::Statement => {
                return crate::SQLError::sql_statement_context(&self.query)
            }
        };
        format!("{kind} \"{}\"", self.query)
    }
}

impl PLpgSQLStmt {
    pub fn unlocated(&self) -> &Self {
        match self {
            Self::Located { statement, .. } => statement.unlocated(),
            _ => self,
        }
    }

    pub fn diagnostic_kind(&self) -> &'static str {
        match self.unlocated() {
            Self::Located { .. } => unreachable!("statement locations were removed"),
            Self::Block(_) => "statement block",
            Self::Assign { .. } => "assignment",
            Self::If { .. } => "IF",
            Self::Case { .. } => "CASE",
            Self::Loop { .. } => "LOOP",
            Self::While { .. } => "WHILE",
            Self::ForI { .. } => "FOR with integer loop variable",
            Self::ForQuery { .. } => "FOR over SELECT rows",
            Self::ForDynamic { .. } => "FOR over EXECUTE statement",
            Self::ForCursor { .. } => "FOR over cursor",
            Self::ForeachArray { .. } => "FOREACH over array",
            Self::Exit { is_exit: true, .. } => "EXIT",
            Self::Exit { is_exit: false, .. } => "CONTINUE",
            Self::Return { .. } => "RETURN",
            Self::ReturnNext { .. } => "RETURN NEXT",
            Self::ReturnQuery { .. } | Self::ReturnQueryExecute { .. } => "RETURN QUERY",
            Self::Raise { .. } => "RAISE",
            Self::Assert { .. } => "ASSERT",
            Self::ExecSQL { .. } => "SQL statement",
            Self::DynExecute { .. } => "EXECUTE",
            Self::Perform { .. } => "PERFORM",
            Self::OpenCursor { .. } => "OPEN",
            Self::FetchCursor { .. } => "FETCH",
            Self::MoveCursor { .. } => "MOVE",
            Self::CloseCursor { .. } => "CLOSE",
            Self::Commit { .. } => "COMMIT",
            Self::Rollback { .. } => "ROLLBACK",
            Self::GetDiagnostics { stacked: true, .. } => "GET STACKED DIAGNOSTICS",
            Self::GetDiagnostics { stacked: false, .. } => "GET DIAGNOSTICS",
        }
    }
}

/// Selectors emitted by `plpgsql_getdiag_kindname` at the parser boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticItem {
    RowCount,
    RoutineOID,
    Context,
    ExceptionContext,
    Detail,
    Hint,
    ReturnedSQLState,
    Column,
    Constraint,
    DataType,
    Message,
    Table,
    Schema,
}

impl DiagnosticItem {
    /// The source type supplied by PL/pgSQL to assignment coercion.
    #[must_use]
    pub const fn source_type(self) -> crate::ColumnType {
        match self {
            Self::RowCount => crate::ColumnType::BigInteger,
            Self::RoutineOID => crate::ColumnType::Oid,
            Self::Context
            | Self::ExceptionContext
            | Self::Detail
            | Self::Hint
            | Self::ReturnedSQLState
            | Self::Column
            | Self::Constraint
            | Self::DataType
            | Self::Message
            | Self::Table
            | Self::Schema => crate::ColumnType::Text,
        }
    }

    pub(super) fn from_parser(kind: &str) -> Result<Self, crate::SQLError> {
        Ok(match kind {
            "ROW_COUNT" => Self::RowCount,
            "PG_ROUTINE_OID" => Self::RoutineOID,
            "PG_CONTEXT" => Self::Context,
            "PG_EXCEPTION_CONTEXT" => Self::ExceptionContext,
            "PG_EXCEPTION_DETAIL" => Self::Detail,
            "PG_EXCEPTION_HINT" => Self::Hint,
            "RETURNED_SQLSTATE" => Self::ReturnedSQLState,
            "COLUMN_NAME" => Self::Column,
            "CONSTRAINT_NAME" => Self::Constraint,
            "PG_DATATYPE_NAME" => Self::DataType,
            "MESSAGE_TEXT" => Self::Message,
            "TABLE_NAME" => Self::Table,
            "SCHEMA_NAME" => Self::Schema,
            _ => {
                return Err(crate::SQLError::Internal(format!(
                    "unknown PL/pgSQL diagnostic item {kind}"
                )))
            }
        })
    }
}
