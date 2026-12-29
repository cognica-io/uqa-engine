//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::plan::UnifiedPlan;

fn command(sql: &str) -> Box<CommandPlan> {
    let UnifiedPlan::Command(command) = UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0))
    else {
        panic!("expected a command");
    };
    command
}

fn message(error: SQLError) -> String {
    assert_eq!(error.sqlstate(), Some("0A000"));
    match error {
        SQLError::Diagnostic { message, .. } | SQLError::Routine { message, .. } => message,
        other => panic!("expected a cursor diagnostic, got {other:?}"),
    }
}

const LOCKED: CursorRowMarks = CursorRowMarks {
    outer: Some(crate::ast::LockStrength::ForUpdate),
    locks_rows: true,
};

#[test]
fn declared_lock_strength_and_executable_marks_are_independent() {
    use crate::ast::LockStrength;
    for strength in [
        LockStrength::ForUpdate,
        LockStrength::ForShare,
        LockStrength::ForNoKeyUpdate,
        LockStrength::ForKeyShare,
    ] {
        let marks = CursorRowMarks {
            outer: Some(strength),
            locks_rows: false,
        };
        let hold =
            validate_query_options(PortalDeclarationContext::SQL, marks, true, None).unwrap_err();
        assert_eq!(hold.detail(), Some("Holdable cursors must be READ ONLY."));
        assert_eq!(
            message(hold),
            format!(
                "DECLARE CURSOR WITH HOLD ... {} is not supported",
                strength.sql_name()
            )
        );
        validate_query_options(PortalDeclarationContext::PLpgSQL, marks, false, Some(true))
            .unwrap();
    }
    let nested = CursorRowMarks {
        outer: None,
        locks_rows: true,
    };
    validate_query_options(PortalDeclarationContext::SQL, nested, true, Some(true)).unwrap();
    let scroll =
        validate_query_options(PortalDeclarationContext::PLpgSQL, nested, false, Some(true))
            .unwrap_err();
    assert_eq!(
        scroll.detail(),
        Some("Scrollable cursors must be READ ONLY.")
    );
    assert_eq!(
        message(scroll),
        "DECLARE SCROLL CURSOR ... FOR UPDATE/SHARE is not supported"
    );
    assert_eq!(nested.scroll_option(None), Some(false));
    assert_eq!(nested.scroll_option(Some(true)), Some(true));
}

#[test]
fn hold_conflict_precedes_scroll_conflict_for_locked_queries() {
    assert_eq!(
        message(
            validate_query_options(PortalDeclarationContext::SQL, LOCKED, true, Some(true))
                .unwrap_err()
        ),
        "DECLARE CURSOR WITH HOLD ... FOR UPDATE is not supported"
    );
}

#[test]
fn scroll_diagnostics_retain_sql_and_procedural_context() {
    for (context, expected) in [
        (
            PortalDeclarationContext::SQL,
            "DECLARE SCROLL CURSOR ... FOR UPDATE is not supported",
        ),
        (
            PortalDeclarationContext::PLpgSQL,
            "DECLARE SCROLL CURSOR ... FOR UPDATE/SHARE is not supported",
        ),
    ] {
        assert_eq!(
            message(validate_query_options(context, LOCKED, false, Some(true)).unwrap_err()),
            expected
        );
        for scroll in [None, Some(false)] {
            validate_query_options(context, LOCKED, false, scroll).unwrap();
        }
        validate_query_options(context, CursorRowMarks::default(), true, Some(true)).unwrap();
    }
}

#[test]
fn only_explicit_scroll_modifying_commands_request_null_tuple_images() {
    for sql in [
        "INSERT INTO t VALUES (1) RETURNING *",
        "UPDATE t SET id = 2 RETURNING *",
        "DELETE FROM t RETURNING *",
    ] {
        let command = command(sql);
        assert!(command_scroll_returns_nulls(&command, Some(true)).unwrap());
        assert!(!command_scroll_returns_nulls(&command, Some(false)).unwrap());
        assert!(!command_scroll_returns_nulls(&command, None).unwrap());
    }
    assert!(!command_scroll_returns_nulls(&command("SHOW work_mem"), Some(true)).unwrap());
}

#[test]
fn merge_scroll_rejects_without_changing_command_cursor_diagnostics() {
    let command = command("MERGE INTO dst d USING src s ON d.id = s.id WHEN MATCHED THEN DELETE");
    assert_eq!(
        message(command_scroll_returns_nulls(&command, Some(true)).unwrap_err()),
        "DECLARE SCROLL CURSOR ... FOR UPDATE/SHARE is not supported"
    );
    assert!(!command_scroll_returns_nulls(&command, None).unwrap());
    let error = cannot_open_command_cursor(&command);
    assert_eq!(error.sqlstate(), Some("42P11"));
    assert!(
        matches!(error, SQLError::Routine { message, .. } if message == "cannot open MERGE query as cursor")
    );
}
