//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cursor declaration restrictions and command descriptor diagnostics.

#[cfg(test)]
mod tests;

use crate::{plan::CommandPlan, SQLError};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PortalDeclarationContext {
    SQL,
    PLpgSQL,
}

pub fn cannot_open_command_cursor(command: &CommandPlan) -> SQLError {
    let tag = match command {
        CommandPlan::Insert(_) => "INSERT",
        CommandPlan::Update(_) => "UPDATE",
        CommandPlan::Delete(_) => "DELETE",
        CommandPlan::Merge(_) => "MERGE",
        CommandPlan::Call { .. } => "CALL",
        CommandPlan::ShowVariable { .. } => "SHOW",
        CommandPlan::Explain { .. } => "EXPLAIN",
        _ => command.name(),
    };
    SQLError::Routine {
        sqlstate: "42P11".into(),
        message: format!("cannot open {tag} query as cursor"),
    }
}

/// SQL DECLARE inspects the outer query's first effective row mark.
/// A PL/pgSQL portal checks whether the executable plan will lock rows.
#[derive(Clone, Copy, Debug, Default)]
pub struct CursorRowMarks {
    pub outer: Option<crate::ast::LockStrength>,
    pub locks_rows: bool,
}

impl CursorRowMarks {
    pub fn scroll_option(self, requested: Option<bool>) -> Option<bool> {
        requested.or(self.locks_rows.then_some(false))
    }
}

pub fn validate_query_options(
    context: PortalDeclarationContext,
    marks: CursorRowMarks,
    hold: bool,
    scroll: Option<bool>,
) -> Result<(), SQLError> {
    let clause = match context {
        PortalDeclarationContext::SQL => marks.outer.map(crate::ast::LockStrength::sql_name),
        PortalDeclarationContext::PLpgSQL => marks.locks_rows.then_some("FOR UPDATE/SHARE"),
    };
    let Some(clause) = clause else { return Ok(()) };
    let (options, detail) = if hold {
        ("CURSOR WITH HOLD", "Holdable cursors must be READ ONLY.")
    } else if scroll == Some(true) {
        ("SCROLL CURSOR", "Scrollable cursors must be READ ONLY.")
    } else {
        return Ok(());
    };
    Err(SQLError::Diagnostic {
        sqlstate: "0A000".into(),
        message: format!("DECLARE {options} ... {clause} is not supported"),
        detail: Some(detail.into()),
        hint: None,
    })
}

pub fn command_scroll_returns_nulls(
    command: &CommandPlan,
    scroll: Option<bool>,
) -> Result<bool, SQLError> {
    if scroll == Some(true) && matches!(command, CommandPlan::Merge(_)) {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "DECLARE SCROLL CURSOR ... FOR UPDATE/SHARE is not supported".into(),
        });
    }
    let null_returning_values = scroll == Some(true)
        && matches!(
            command,
            CommandPlan::Insert(_) | CommandPlan::Update(_) | CommandPlan::Delete(_)
        );
    Ok(null_returning_values)
}
