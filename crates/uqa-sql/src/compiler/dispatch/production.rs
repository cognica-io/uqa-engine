//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Parsed-message destinations admit statement slots and shared position metadata before publication.

use super::{ParsedStatement, Result, SQLError};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

/// Parse the complete message with the established parser and admit the project-owned statement vector and source-position index. Parser-owned protobuf nodes move into their original statement slots without copying; their opaque parser allocation remains with that dependency's existing lifetime.
pub fn parse_statements_with_control<'sql>(
    sql: &'sql str,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<ParsedStatement<'sql>>>> {
    control.check()?;
    let parsed = crate::parser::parse(sql)?;
    control.check()?;
    let mut output = ProductionVec::new(*control);
    output.reserve(parsed.protobuf.stmts.len())?;
    let positions = super::super::source::StatementSource::shared_with_control(sql, control)?;
    for raw in parsed.protobuf.stmts {
        control.check()?;
        let node = raw
            .stmt
            .ok_or_else(|| SQLError::Internal("parser returned an empty statement".into()))?;
        let source = statement_source(sql, raw.stmt_location, raw.stmt_len)?;
        output.push_produced(control.finish(
            ParsedStatement {
                sql: source,
                message: sql,
                positions: std::sync::Arc::clone(&positions),
                node,
                settings: crate::parser::settings(),
            },
            control.empty_reservation(),
        )?)?;
    }
    Ok(output.finish()?)
}

fn statement_source(sql: &str, location: i32, length: i32) -> Result<&str> {
    let start = usize::try_from(location)
        .map_err(|_| SQLError::Internal("parser returned a negative statement offset".into()))?;
    let end = if length == 0 {
        sql.len()
    } else {
        let length = usize::try_from(length).map_err(|_| {
            SQLError::Internal("parser returned a negative statement length".into())
        })?;
        start
            .checked_add(length)
            .ok_or_else(|| SQLError::Internal("parser statement offset overflow".into()))?
    };
    sql.get(start..end)
        .ok_or_else(|| SQLError::Internal("parser statement bounds do not match SQL text".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_core::{memory::MemoryBudget, CancellationToken};

    #[test]
    fn admitted_statements_preserve_message_slices_and_shared_original_positions() {
        let sql = "SELECT '🙂'; SELECT t.value; SELECT 3";
        let expected = super::super::parse_statements(sql).unwrap();
        let budget = MemoryBudget::new(1 << 20);
        let token = CancellationToken::new();
        let control = ProductionControl::new(&budget, &token, &token);
        let actual = parse_statements_with_control(sql, &control).unwrap();
        assert_eq!(actual.len(), 3);
        for (expected, actual) in expected.iter().zip(actual.iter()) {
            assert_eq!(actual.sql(), expected.sql());
            assert_eq!(
                serde_json::to_value(actual.compile().unwrap()).unwrap(),
                serde_json::to_value(expected.compile().unwrap()).unwrap()
            );
        }
        assert!(budget.used() > actual.reserved_bytes());
        drop(actual);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn nested_scalar_subqueries_preserve_compilation_and_parser_resource_ownership() {
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let budget = MemoryBudget::new(1 << 20);
        let control = ProductionControl::new(&budget, &original, &invoking);
        for depth in [16, 24, 64] {
            let sql = format!(
                "SELECT {}parent.c0{} FROM root AS parent",
                "(SELECT ".repeat(depth),
                ")".repeat(depth)
            );
            let statements = parse_statements_with_control(&sql, &control).unwrap();
            assert_eq!(statements.len(), 1);
            assert_eq!(statements[0].sql(), sql);
            statements[0].compile().unwrap();
            drop(statements);
            assert_eq!(budget.used(), 0);

            let empty = MemoryBudget::new(0);
            let constrained = ProductionControl::new(&empty, &original, &invoking);
            let error = parse_statements_with_control(&sql, &constrained).unwrap_err();
            assert_eq!(error.sqlstate(), Some("53200"));
            assert_eq!(empty.used(), 0);

            let malformed = format!(
                "SELECT {}1{}",
                "(SELECT ".repeat(depth),
                ")".repeat(depth - 1)
            );
            let error = parse_statements_with_control(&malformed, &control).unwrap_err();
            assert_eq!(error.sqlstate(), Some("42601"));
            assert!(error.to_string().contains("syntax error at end of input"));
            assert_eq!(budget.used(), 0);
        }
    }

    #[test]
    fn nested_scalar_subqueries_admit_suspended_targets_and_observe_both_cancellations() {
        let sql = "SELECT (SELECT (SELECT 1 AS inherited)), (SELECT 2) AS sibling";
        for cancel_original in [false, true] {
            let original = CancellationToken::new();
            let invoking = CancellationToken::new();
            let budget = MemoryBudget::new(1 << 20);
            let control = ProductionControl::new(&budget, &original, &invoking);
            let parsed = parse_statements_with_control(sql, &control).unwrap();
            let retained = budget.used();
            let held = budget.reserve(budget.limit() - retained).unwrap();
            let error = parsed[0].compile().unwrap_err();
            assert_eq!(error.sqlstate(), Some("53200"));
            drop(held);
            assert_eq!(budget.used(), retained);
            let crate::Statement::Select(select) = parsed[0].compile().unwrap() else {
                panic!("expected SELECT");
            };
            assert_eq!(
                select
                    .projections
                    .iter()
                    .map(|p| p.alias.as_deref())
                    .collect::<Vec<_>>(),
                [Some("inherited"), Some("sibling")]
            );
            assert_eq!(budget.used(), retained);
            if cancel_original {
                original.cancel();
            } else {
                invoking.cancel();
            }
            assert_eq!(parsed[0].compile().unwrap_err().sqlstate(), Some("57014"));
            drop(parsed);
            assert_eq!(budget.used(), 0);
        }
    }

    #[test]
    fn cancelled_parse_does_not_enter_the_external_parser() {
        let budget = MemoryBudget::new(1 << 20);
        let token = CancellationToken::new();
        token.cancel();
        let control = ProductionControl::new(&budget, &token, &token);
        assert!(control.check().is_err());
        let allocation = allocation_counter::measure(|| {
            assert_eq!(
                parse_statements_with_control("SELECT (", &control)
                    .unwrap_err()
                    .sqlstate(),
                Some("57014")
            );
        });
        assert_eq!(allocation.count_total, 0);
        assert_eq!(budget.used(), 0);
    }
}
