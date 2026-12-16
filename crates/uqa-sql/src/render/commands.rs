//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Rendering for data-modifying statement trees.

use super::{
    assignment_targets_sql, assignments_sql, expr_list, from_sql, ident, only_relation,
    render_expr, render_returning, render_target_alias, rows_sql, select_sql, with_sql,
};
use crate::ast::{DeleteStmt, InsertStmt, MergeStmt, MergeWhen, OnConflictAction, UpdateStmt};
use crate::SQLError;

pub(super) fn insert_sql(statement: &InsertStmt) -> Result<String, SQLError> {
    let mut rendered = with_sql(&statement.with)?;
    rendered.push_str("INSERT INTO ");
    rendered.push_str(&only_relation(
        &statement.table,
        statement.include_descendants,
    ));
    render_target_alias(&mut rendered, &statement.table, &statement.target_qualifier);
    if !statement.columns.is_empty() {
        rendered.push_str(" (");
        rendered.push_str(&assignment_targets_sql(&statement.columns)?);
        rendered.push(')');
    }
    if let Some(overriding) = statement.overriding {
        rendered.push(' ');
        rendered.push_str(overriding.sql());
    }
    if statement.rows.as_slice() == [Vec::new()] {
        rendered.push_str(" DEFAULT VALUES");
    } else if !statement.rows.is_empty() {
        rendered.push_str(" VALUES ");
        rendered.push_str(&rows_sql(&statement.rows)?);
    } else if let Some(select) = statement.select_source.as_deref() {
        rendered.push(' ');
        rendered.push_str(&select_sql(select)?);
    }
    if let Some(conflict) = &statement.on_conflict {
        rendered.push_str(" ON CONFLICT");
        if let crate::ast::ConflictTargetConstraint::Named(constraint) = &conflict.constraint {
            rendered.push_str(" ON CONSTRAINT ");
            rendered.push_str(&ident(constraint));
        }
        if !conflict.conflict_columns.is_empty() || !conflict.expressions.is_empty() {
            rendered.push_str(" (");
            let keys = conflict
                .conflict_columns
                .iter()
                .map(|name| Ok(ident(name)))
                .chain(conflict.expressions.iter().enumerate().map(|(i, expr)| {
                    let mut key = format!("({})", render_expr(expr)?);
                    if let Some(name) = conflict.constraint.collation(i) {
                        key.push_str(" COLLATE ");
                        key.push_str(name);
                    }
                    if let Some(name) = conflict.constraint.operator_class(i) {
                        key.push(' ');
                        key.push_str(name);
                    }
                    Ok(key)
                }))
                .collect::<Result<Vec<_>, SQLError>>()?;
            rendered.push_str(&keys.join(", "));
            rendered.push(')');
        }
        if let Some(predicate) = &conflict.predicate {
            rendered.push_str(" WHERE ");
            rendered.push_str(&render_expr(predicate)?);
        }
        match &conflict.action {
            OnConflictAction::Nothing => rendered.push_str(" DO NOTHING"),
            OnConflictAction::Update {
                assignments,
                r#where,
            } => {
                rendered.push_str(" DO UPDATE SET ");
                rendered.push_str(&assignments_sql(assignments)?);
                if let Some(predicate) = r#where {
                    rendered.push_str(" WHERE ");
                    rendered.push_str(&render_expr(predicate)?);
                }
            }
        }
    }
    render_returning(
        &mut rendered,
        &statement.returning_aliases,
        &statement.returning,
    )?;
    Ok(rendered)
}

pub(super) fn update_sql(statement: &UpdateStmt) -> Result<String, SQLError> {
    let mut rendered = with_sql(&statement.with)?;
    rendered.push_str("UPDATE ");
    rendered.push_str(&only_relation(
        &statement.table,
        statement.include_descendants,
    ));
    render_target_alias(&mut rendered, &statement.table, &statement.target_qualifier);
    rendered.push_str(" SET ");
    rendered.push_str(&assignments_sql(&statement.assignments)?);
    if let Some(source) = &statement.from {
        rendered.push_str(" FROM ");
        rendered.push_str(&from_sql(source)?);
    }
    if let Some(predicate) = &statement.r#where {
        rendered.push_str(" WHERE ");
        rendered.push_str(&render_expr(predicate)?);
    }
    render_returning(
        &mut rendered,
        &statement.returning_aliases,
        &statement.returning,
    )?;
    Ok(rendered)
}

pub(super) fn delete_sql(statement: &DeleteStmt) -> Result<String, SQLError> {
    let mut rendered = with_sql(&statement.with)?;
    rendered.push_str("DELETE FROM ");
    rendered.push_str(&only_relation(
        &statement.table,
        statement.include_descendants,
    ));
    render_target_alias(&mut rendered, &statement.table, &statement.target_qualifier);
    if let Some(source) = &statement.using {
        rendered.push_str(" USING ");
        rendered.push_str(&from_sql(source)?);
    }
    if let Some(predicate) = &statement.r#where {
        rendered.push_str(" WHERE ");
        rendered.push_str(&render_expr(predicate)?);
    }
    render_returning(
        &mut rendered,
        &statement.returning_aliases,
        &statement.returning,
    )?;
    Ok(rendered)
}

pub(super) fn merge_sql(statement: &MergeStmt) -> Result<String, SQLError> {
    let mut rendered = with_sql(&statement.with)?;
    rendered.push_str("MERGE INTO ");
    rendered.push_str(&only_relation(
        &statement.target,
        statement.include_descendants,
    ));
    render_target_alias(
        &mut rendered,
        &statement.target,
        &statement.target_qualifier,
    );
    rendered.push_str(" USING ");
    rendered.push_str(&from_sql(&statement.source)?);
    rendered.push_str(" ON ");
    rendered.push_str(&render_expr(&statement.join_condition)?);
    for clause in &statement.when_clauses {
        let (matching, condition) = match clause {
            MergeWhen::UpdateMatched { condition, .. }
            | MergeWhen::DeleteMatched { condition }
            | MergeWhen::NothingMatched { condition } => ("MATCHED", condition),
            MergeWhen::UpdateNotMatchedBySource { condition, .. }
            | MergeWhen::DeleteNotMatchedBySource { condition }
            | MergeWhen::NothingNotMatchedBySource { condition } => {
                ("NOT MATCHED BY SOURCE", condition)
            }
            MergeWhen::InsertNotMatched { condition, .. }
            | MergeWhen::NothingNotMatched { condition } => ("NOT MATCHED BY TARGET", condition),
        };
        rendered.push_str(" WHEN ");
        rendered.push_str(matching);
        if let Some(condition) = condition {
            rendered.push_str(" AND ");
            rendered.push_str(&render_expr(condition)?);
        }
        rendered.push_str(" THEN ");
        match clause {
            MergeWhen::UpdateMatched { assignments, .. }
            | MergeWhen::UpdateNotMatchedBySource { assignments, .. } => {
                rendered.push_str("UPDATE SET ");
                rendered.push_str(&assignments_sql(assignments)?);
            }
            MergeWhen::DeleteMatched { .. } | MergeWhen::DeleteNotMatchedBySource { .. } => {
                rendered.push_str("DELETE");
            }
            MergeWhen::InsertNotMatched {
                columns,
                overriding,
                values,
                ..
            } => {
                rendered.push_str("INSERT");
                if !columns.is_empty() {
                    rendered.push_str(" (");
                    rendered.push_str(&assignment_targets_sql(columns)?);
                    rendered.push(')');
                }
                if let Some(overriding) = overriding {
                    rendered.push(' ');
                    rendered.push_str(overriding.sql());
                }
                if values.is_empty() {
                    rendered.push_str(" DEFAULT VALUES");
                } else {
                    rendered.push_str(" VALUES (");
                    rendered.push_str(&expr_list(values)?);
                    rendered.push(')');
                }
            }
            MergeWhen::NothingMatched { .. }
            | MergeWhen::NothingNotMatched { .. }
            | MergeWhen::NothingNotMatchedBySource { .. } => rendered.push_str("DO NOTHING"),
        }
    }
    render_returning(
        &mut rendered,
        &statement.returning_aliases,
        &statement.returning,
    )?;
    Ok(rendered)
}
