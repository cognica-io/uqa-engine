//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::events::compile_drop_relation_component;
use super::routines::compile_role_recipients;
use super::{compile_expr, Result, SQLError};
use crate::ast::{CatalogObjectName, RowCommand, RowPolicyAction, RowPolicyClauses, RowPolicyStmt};
use pg_query::protobuf::{
    AlterPolicyStmt, CreatePolicyStmt, DropBehavior, DropStmt, Node, RangeVar,
};

fn clauses(
    roles: &[Node],
    using: Option<&Node>,
    with_check: Option<&Node>,
    context: &str,
) -> Result<RowPolicyClauses> {
    Ok(RowPolicyClauses {
        roles: compile_role_recipients(roles, context)?,
        using: using.map(compile_expr).transpose()?.map(Box::new),
        with_check: with_check.map(compile_expr).transpose()?.map(Box::new),
    })
}

fn table(relation: Option<&RangeVar>, context: &str) -> Result<CatalogObjectName> {
    let relation =
        relation.ok_or_else(|| SQLError::Internal(format!("{context} without a relation")))?;
    Ok(CatalogObjectName::from(relation))
}

pub(super) fn create(statement: &CreatePolicyStmt) -> Result<RowPolicyStmt> {
    let command = if statement.cmd_name.eq_ignore_ascii_case("ALL") {
        None
    } else {
        let command = [
            RowCommand::Select,
            RowCommand::Insert,
            RowCommand::Update,
            RowCommand::Delete,
        ]
        .into_iter()
        .find(|command| statement.cmd_name.eq_ignore_ascii_case(command.sql_name()))
        .ok_or_else(|| {
            SQLError::Internal(format!("unknown policy command {}", statement.cmd_name))
        })?;
        Some(command)
    };
    Ok(RowPolicyStmt {
        table: table(statement.table.as_ref(), "CREATE POLICY")?,
        name: statement.policy_name.clone(),
        action: RowPolicyAction::Create {
            command,
            permissive: statement.permissive,
            clauses: clauses(
                &statement.roles,
                statement.qual.as_deref(),
                statement.with_check.as_deref(),
                "CREATE POLICY",
            )?,
        },
    })
}

pub(super) fn alter(statement: &AlterPolicyStmt) -> Result<RowPolicyStmt> {
    Ok(RowPolicyStmt {
        table: table(statement.table.as_ref(), "ALTER POLICY")?,
        name: statement.policy_name.clone(),
        action: RowPolicyAction::Alter(clauses(
            &statement.roles,
            statement.qual.as_deref(),
            statement.with_check.as_deref(),
            "ALTER POLICY",
        )?),
    })
}

pub(super) fn drop_policy(statement: &DropStmt) -> Result<RowPolicyStmt> {
    let (name, table) = compile_drop_relation_component(statement, "DROP POLICY")?;
    Ok(RowPolicyStmt {
        name,
        table,
        action: RowPolicyAction::Drop {
            if_exists: statement.missing_ok,
            cascade: statement.behavior() == DropBehavior::DropCascade,
        },
    })
}

#[cfg(test)]
mod tests;
