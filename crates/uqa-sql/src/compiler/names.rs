//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Qualified-name rendering and durable relation-envelope validation.

use super::{extract_strings, Node, RangeVar, Result, SQLError};
use crate::ast::{OnCommitAction, RelationPersistence};

/// The alias written for a relation, if any.
pub(crate) fn range_var_alias(r: &RangeVar) -> Option<String> {
    r.alias
        .as_ref()
        .map(|alias| alias.aliasname.clone())
        .filter(|alias| !alias.is_empty())
}

impl From<&RangeVar> for crate::ast::CatalogObjectName {
    fn from(relation: &RangeVar) -> Self {
        Self {
            catalog: (!relation.catalogname.is_empty()).then(|| relation.catalogname.clone()),
            schema: (!relation.schemaname.is_empty()).then(|| relation.schemaname.clone()),
            name: relation.relname.clone(),
        }
    }
}

pub(crate) fn range_var_name(relation: &RangeVar) -> Result<String> {
    local_relation_name(
        &relation.catalogname,
        &relation.schemaname,
        &relation.relname,
    )
}

pub(crate) fn local_relation_name(database: &str, schema: &str, name: &str) -> Result<String> {
    check_relation_database(database, format_args!("{schema}.{name}"))?;
    Ok(schema_relation_name(schema, name))
}

pub(crate) fn check_relation_database(
    database: &str,
    relation: impl std::fmt::Display,
) -> Result<()> {
    check_database_reference(database, format_args!("\"{database}.{relation}\""))
}

pub(in crate::compiler) fn check_database_reference(
    database: &str,
    reference: impl std::fmt::Display,
) -> Result<()> {
    if !database.is_empty() && database != crate::catalog::DATABASE_NAME {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: format!("cross-database references are not implemented: {reference}"),
        });
    }
    Ok(())
}

/// A relation whose database is represented separately by the caller.
pub(super) fn schema_relation_name(schema: &str, name: &str) -> String {
    if schema.is_empty() {
        render_relation_component(name)
    } else {
        format!(
            "{}.{}",
            render_relation_component(schema),
            render_relation_component(name)
        )
    }
}

/// Preserve the declared persistence of durable, temporary and unlogged relations.
pub(crate) fn relation_persistence(
    relation: &RangeVar,
    statement: &str,
) -> Result<RelationPersistence> {
    match relation.relpersistence.as_str() {
        "" | "p" => Ok(RelationPersistence::Permanent),
        "t" => Ok(RelationPersistence::Temporary),
        "u" => Ok(RelationPersistence::Unlogged),
        other => Err(SQLError::Unsupported(format!(
            "{statement}: relation persistence `{other}` is not supported"
        ))),
    }
}

pub(crate) fn compile_on_commit(
    action: pg_query::protobuf::OnCommitAction,
    persistence: RelationPersistence,
) -> Result<OnCommitAction> {
    use pg_query::protobuf::OnCommitAction as PgOnCommitAction;

    if persistence != RelationPersistence::Temporary
        && !matches!(
            action,
            PgOnCommitAction::Undefined | PgOnCommitAction::OncommitNoop
        )
    {
        return Err(SQLError::Routine {
            sqlstate: "42P16".into(),
            message: "ON COMMIT can only be used on temporary tables".into(),
        });
    }
    Ok(match action {
        PgOnCommitAction::Undefined
        | PgOnCommitAction::OncommitNoop
        | PgOnCommitAction::OncommitPreserveRows => OnCommitAction::PreserveRows,
        PgOnCommitAction::OncommitDeleteRows => OnCommitAction::DeleteRows,
        PgOnCommitAction::OncommitDrop => OnCommitAction::Drop,
    })
}

pub(crate) fn validate_create_table_envelope(
    stmt: &pg_query::protobuf::CreateStmt,
    statement: &str,
) -> Result<()> {
    let relation = stmt
        .relation
        .as_ref()
        .ok_or_else(|| SQLError::Internal(format!("{statement} without relation")))?;
    let persistence = relation_persistence(relation, statement)?;
    if stmt.of_typename.is_some() {
        return Err(SQLError::Unsupported(format!(
            "{statement}: typed tables are not supported"
        )));
    }
    if !stmt.constraints.is_empty() {
        return Err(SQLError::Unsupported(format!(
            "{statement}: out-of-line constraint payloads are not supported"
        )));
    }
    if !stmt.options.is_empty() {
        return Err(SQLError::Unsupported(format!(
            "{statement}: table storage options are not supported"
        )));
    }
    compile_on_commit(stmt.oncommit(), persistence)?;
    Ok(())
}

pub(crate) fn render_relation_component(component: &str) -> String {
    let mut output = String::new();
    write_relation_component(component, &mut output).expect("writing into a String cannot fail");
    output
}

pub(crate) fn write_relation_component(
    component: &str,
    output: &mut impl std::fmt::Write,
) -> std::fmt::Result {
    let can_render_bare = component
        .bytes()
        .enumerate()
        .all(|(index, byte)| match byte {
            b'a'..=b'z' | b'_' => true,
            b'0'..=b'9' | b'$' => index != 0,
            _ => false,
        });
    if can_render_bare && !component.is_empty() {
        output.write_str(component)
    } else {
        output.write_char('"')?;
        for (index, part) in component.split('"').enumerate() {
            if index != 0 {
                output.write_str("\"\"")?;
            }
            output.write_str(part)?;
        }
        output.write_char('"')
    }
}

pub(crate) fn compile_qualified_name(parts: &[Node], statement: &str) -> Result<String> {
    let parts = extract_strings(parts)?;
    if parts.is_empty() {
        return Err(SQLError::Internal(format!(
            "{statement} without a routine name"
        )));
    }
    if parts.len() > 2 {
        return Err(SQLError::Unsupported(format!(
            "{statement}: cross-database routine names are not supported"
        )));
    }
    Ok(parts
        .iter()
        .map(|part| render_relation_component(part))
        .collect::<Vec<_>>()
        .join("."))
}
