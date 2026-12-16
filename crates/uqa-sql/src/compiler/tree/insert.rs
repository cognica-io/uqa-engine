//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! INSERT and ON CONFLICT lowering.

use super::{
    compile_expr, compile_returning_clause, compile_select, compile_with_clause, range_var_alias,
    range_var_name, Expr, InsertStmt, NodeEnum, Result, SQLError,
};
use crate::compiler::dml::{compile_assignment_target, compile_set_clause};

pub(in crate::compiler) fn compile_insert(
    stmt: &pg_query::protobuf::InsertStmt,
) -> Result<InsertStmt> {
    let relation = stmt
        .relation
        .as_ref()
        .ok_or_else(|| SQLError::Internal("INSERT without relation".into()))?;
    let table = range_var_name(relation)?;
    let target_qualifier = relation
        .alias
        .as_ref()
        .map(|alias| alias.aliasname.as_str())
        .filter(|alias| !alias.is_empty())
        .unwrap_or(&relation.relname)
        .to_string();
    let columns = stmt
        .cols
        .iter()
        .map(|column| match column.node.as_ref() {
            Some(NodeEnum::ResTarget(target)) if !target.name.is_empty() => {
                compile_assignment_target(target)
            }
            other => Err(SQLError::Internal(format!(
                "INSERT column target is malformed: {other:?}"
            ))),
        })
        .collect::<Result<Vec<_>>>()?;
    let mut rows = Vec::new();
    let select_source = if let Some(select_node) = stmt.select_stmt.as_ref() {
        let select_inner = select_node
            .node
            .as_ref()
            .ok_or_else(|| SQLError::Internal("INSERT select_stmt empty".into()))?;
        let select = match select_inner {
            NodeEnum::SelectStmt(s) => s,
            _ => return Err(SQLError::Unsupported("INSERT body must be SELECT".into())),
        };
        for row_node in &select.values_lists {
            let inner = row_node
                .node
                .as_ref()
                .ok_or_else(|| SQLError::Internal("INSERT VALUES contains an empty row".into()))?;
            let list = match inner {
                NodeEnum::List(l) => l,
                other => {
                    return Err(SQLError::Internal(format!(
                        "INSERT VALUES expected a row list, got {other:?}"
                    )));
                }
            };
            let row: Vec<Expr> = list
                .items
                .iter()
                .map(compile_expr)
                .collect::<Result<Vec<_>>>()?;
            rows.push(row);
        }
        // INSERT ... SELECT: when the body has no values_lists but does
        // have a from_clause / target_list, treat it as `INSERT FROM
        // SELECT` and forward the inner SELECT.
        if rows.is_empty()
            && (select.op != pg_query::protobuf::SetOperation::SetopNone as i32
                || !select.from_clause.is_empty()
                || !select.target_list.is_empty())
        {
            Some(Box::new(compile_select(select)?))
        } else {
            None
        }
    } else {
        // PostgreSQL represents DEFAULT VALUES by omitting select_stmt; one empty input row preserves its one-row cardinality while letting the ordinary default pipeline fill it.
        rows.push(Vec::new());
        None
    };
    let on_conflict = stmt
        .on_conflict_clause
        .as_ref()
        .map(|c| compile_on_conflict(c.as_ref()))
        .transpose()?;
    let (returning, returning_aliases) = compile_returning_clause(stmt.returning_clause.as_ref())?;
    let with = match stmt.with_clause.as_ref() {
        Some(wc) => compile_with_clause(wc)?,
        None => Vec::new(),
    };
    Ok(InsertStmt {
        table,
        target_relation_bound: false,
        target_qualifier,
        target_alias: range_var_alias(relation),
        include_descendants: relation.inh,
        columns,
        overriding: compile_overriding(stmt.r#override)?,
        with,
        rows,
        select_source,
        on_conflict,
        returning,
        returning_aliases,
    })
}

/// The `OVERRIDING` clause of an `INSERT` or a `MERGE` insert action.
pub(in crate::compiler) fn compile_overriding(
    kind: i32,
) -> Result<Option<crate::ast::OverridingKind>> {
    use pg_query::protobuf::OverridingKind as PgOverriding;
    match PgOverriding::try_from(kind) {
        Ok(PgOverriding::Undefined | PgOverriding::OverridingNotSet) => Ok(None),
        Ok(PgOverriding::OverridingSystemValue) => {
            Ok(Some(crate::ast::OverridingKind::SystemValue))
        }
        Ok(PgOverriding::OverridingUserValue) => Ok(Some(crate::ast::OverridingKind::UserValue)),
        Err(_) => Err(SQLError::Internal(format!(
            "INSERT has an unknown OVERRIDING kind {kind}"
        ))),
    }
}

pub(in crate::compiler) fn compile_on_conflict(
    clause: &pg_query::protobuf::OnConflictClause,
) -> Result<crate::ast::OnConflict> {
    use crate::ast::{OnConflict, OnConflictAction};
    use pg_query::protobuf::OnConflictAction as PgAction;

    use crate::ast::ConflictTargetConstraint;
    let mut conflict_columns = Vec::new();
    let mut expressions = Vec::new();
    let mut constraint = ConflictTargetConstraint::Unqualified;
    if let Some(infer) = &clause.infer {
        let qualified=infer.index_elems.iter().any(|elem|{
            matches!(elem.node.as_ref(),Some(NodeEnum::IndexElem(index)) if !index.collation.is_empty() || !index.opclass.is_empty())
        });
        let mut classes = Vec::new();
        let mut collations = Vec::new();
        for elem in &infer.index_elems {
            let Some(NodeEnum::IndexElem(index)) = elem.node.as_ref() else {
                return Err(SQLError::Unsupported("ON CONFLICT inference target".into()));
            };
            let expression = if !index.name.is_empty() {
                Expr::Column(index.name.clone().into())
            } else if let Some(expression) = &index.expr {
                compile_expr(expression)?
            } else {
                return Err(SQLError::Internal(
                    "empty ON CONFLICT inference element".into(),
                ));
            };
            if qualified {
                if !index.opclass.is_empty() {
                    classes.resize(expressions.len(), None);
                    classes.push(Some(crate::compiler::domains::qualified_name(
                        &index.opclass,
                    )?));
                }
                collations.push(
                    (!index.collation.is_empty())
                        .then(|| super::compile_collation_name(&index.collation))
                        .transpose()?,
                );
                expressions.push(expression);
            } else if let Expr::Column(column) = &expression {
                conflict_columns.push(column.to_string());
            } else {
                expressions.push(expression);
            }
        }
        if !classes.is_empty() {
            constraint = ConflictTargetConstraint::Qualified {
                collations,
                classes,
            };
        } else if qualified {
            constraint = ConflictTargetConstraint::Collations(collations);
        } else if !infer.conname.is_empty() {
            constraint = ConflictTargetConstraint::Named(infer.conname.clone());
        }
    }

    let action = match clause.action() {
        PgAction::OnconflictNothing => OnConflictAction::Nothing,
        PgAction::OnconflictUpdate => {
            let assignments = compile_set_clause(&clause.target_list, "ON CONFLICT UPDATE")?;
            let where_clause = clause
                .where_clause
                .as_ref()
                .map(|w| compile_expr(w))
                .transpose()?;
            OnConflictAction::Update {
                assignments,
                r#where: where_clause.map(Box::new),
            }
        }
        PgAction::OnconflictNone | PgAction::Undefined => {
            return Err(SQLError::Unsupported(
                "ON CONFLICT without action specifier".into(),
            ));
        }
    };

    Ok(OnConflict {
        predicate: clause
            .infer
            .as_ref()
            .and_then(|infer| infer.where_clause.as_deref())
            .map(compile_expr)
            .transpose()?
            .map(Box::new),
        constraint,
        conflict_columns,
        expressions,
        action,
    })
}

// -------------------------------------------------------------------------
// SELECT
// -------------------------------------------------------------------------
