//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lower relation namespace moves to their owning lifecycle statements.

use super::{range_var_name, render_relation_component, Result, SQLError};
use crate::ast::{
    AlterForeignTableAction, AlterForeignTableStmt, AlterSequence, AlterTableAction,
    AlterTableStmt, AlterViewAction, AlterViewKind, AlterViewStmt, SequenceLifecycle, Statement,
};
use crate::catalog::resolution::RelationKind;

pub(super) fn compile_alter_object_schema(
    stmt: &pg_query::protobuf::AlterObjectSchemaStmt,
) -> Result<Statement> {
    use pg_query::protobuf::ObjectType;
    if let Some(routine) = super::routines::compile_routine_name_change(
        stmt.object_type(),
        stmt.object.as_deref(),
        &stmt.newschema,
        true,
    )? {
        return Ok(routine);
    }
    let relation = stmt
        .relation
        .as_ref()
        .ok_or_else(|| SQLError::Internal("ALTER SET SCHEMA without relation".into()))?;
    let kind = match stmt.object_type() {
        ObjectType::ObjectSequence => RelationKind::Sequence,
        ObjectType::ObjectTable => RelationKind::Table,
        ObjectType::ObjectView => RelationKind::View,
        ObjectType::ObjectMatview => RelationKind::MaterializedView,
        ObjectType::ObjectForeignTable => RelationKind::ForeignTable,
        other => {
            return Err(SQLError::Unsupported(format!(
                "ALTER {other:?} SET SCHEMA is not supported"
            )))
        }
    };
    Statement::move_relation_to_schema(
        kind,
        range_var_name(relation)?,
        relation.relname.clone(),
        &stmt.newschema,
        stmt.missing_ok,
    )
}

impl Statement {
    /// Lower an explicit namespace change or a move of an installed extension member.
    pub fn move_relation_to_schema(
        kind: RelationKind,
        name: String,
        qualifier: String,
        schema: &str,
        if_exists: bool,
    ) -> Result<Self> {
        let schema = render_relation_component(schema);
        match kind {
            RelationKind::Sequence => Ok(Statement::AlterSequence(AlterSequence {
                name,
                if_exists,
                lifecycle: SequenceLifecycle::SetSchema { schema },
                ..AlterSequence::default()
            })),
            RelationKind::Table => Ok(Statement::AlterTable(AlterTableStmt {
                table: name,
                qualifier,
                if_exists,
                recurse: false,
                actions: vec![AlterTableAction::SetSchema { schema }],
            })),
            RelationKind::View | RelationKind::MaterializedView => {
                Ok(Statement::AlterView(AlterViewStmt {
                    name,
                    kind: if kind == RelationKind::View {
                        AlterViewKind::View
                    } else {
                        AlterViewKind::MaterializedView
                    },
                    if_exists,
                    action: AlterViewAction::SetSchema(schema),
                }))
            }
            RelationKind::ForeignTable => Ok(Statement::AlterForeignTable(AlterForeignTableStmt {
                name,
                if_exists,
                action: AlterForeignTableAction::SetSchema(schema),
            })),
            other => Err(SQLError::Unsupported(format!(
                "ALTER {other:?} SET SCHEMA is not supported"
            ))),
        }
    }
}
