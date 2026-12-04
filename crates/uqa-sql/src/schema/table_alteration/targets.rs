//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve ALTER TABLE names before locking and lower the revalidated relation kind afterward.
use super::syntax::{
    alter_foreign_table_from_table_syntax, alter_sequence_from_table_syntax,
    alter_view_from_table_syntax,
};
use crate::catalog::resolution::RelationKind;
use crate::{
    ast::{AlterForeignTableStmt, AlterSequence, AlterTableAction, AlterTableStmt, AlterViewStmt},
    catalog::resolution::RelationResolution,
    schema::relation_alteration::RelationAlterTarget,
    SQLError,
};

pub enum BoundTableAlteration {
    Table(AlterTableStmt),
    Sequence(AlterSequence),
    View(AlterViewStmt),
    ForeignTable(AlterForeignTableStmt),
    IndexRename {
        name: String,
        new_name: String,
    },
    ViewEvents {
        name: String,
        actions: Vec<AlterTableAction>,
    },
    ForeignTableEvents {
        name: String,
        actions: Vec<AlterTableAction>,
    },
}

pub fn table_alter_target(
    resolution: RelationResolution,
    statement: &AlterTableStmt,
    notice: &mut dyn FnMut(&str),
) -> Result<Option<RelationAlterTarget>, SQLError> {
    RelationAlterTarget::resolve(resolution, &statement.table, statement.if_exists, notice)
}

pub fn bind_table_alteration(
    target: RelationAlterTarget,
    mut statement: AlterTableStmt,
) -> Result<BoundTableAlteration, SQLError> {
    let RelationAlterTarget {
        canonical,
        relation,
        kind,
    } = target;
    let bound = match kind {
        RelationKind::Index
            if matches!(
                statement.actions.as_slice(),
                [AlterTableAction::RenameTable { .. }]
            ) =>
        {
            let AlterTableAction::RenameTable { to } = &statement.actions[0] else {
                unreachable!();
            };
            BoundTableAlteration::IndexRename {
                name: canonical,
                new_name: to.clone(),
            }
        }
        RelationKind::Table => {
            statement.table = canonical;
            BoundTableAlteration::Table(statement)
        }
        RelationKind::Sequence => BoundTableAlteration::Sequence(alter_sequence_from_table_syntax(
            &canonical, &statement,
        )?),
        RelationKind::ForeignTable => {
            match alter_foreign_table_from_table_syntax(&canonical, &statement)? {
                Some(change) => BoundTableAlteration::ForeignTable(change),
                None => BoundTableAlteration::ForeignTableEvents {
                    name: canonical,
                    actions: statement.actions,
                },
            }
        }
        RelationKind::View | RelationKind::MaterializedView => {
            let view_kind = if kind == RelationKind::View {
                crate::ast::AlterViewKind::View
            } else {
                crate::ast::AlterViewKind::MaterializedView
            };
            match alter_view_from_table_syntax(&canonical, &relation.name, view_kind, &statement)? {
                Some(change) => BoundTableAlteration::View(change),
                None => BoundTableAlteration::ViewEvents {
                    name: canonical,
                    actions: statement.actions,
                },
            }
        }
        // `RangeVarCallbackForAlterRelation` wants composite types altered through ALTER TYPE.
        RelationKind::CompositeType => {
            let local = uqa_core::RelationIdentity::from_legacy_name(&canonical)
                .map_or_else(|_| canonical.clone(), |relation| relation.name);
            return Err(SQLError::Diagnostic {
                sqlstate: "42809".into(),
                message: format!("\"{local}\" is a composite type"),
                detail: None,
                hint: Some("Use ALTER TYPE instead.".into()),
            });
        }
        _ => {
            return Err(SQLError::Routine {
                sqlstate: "42809".into(),
                message: format!("ALTER TABLE: relation `{canonical}` is a {kind}, not a table"),
            });
        }
    };
    Ok(bound)
}

#[cfg(test)]
mod tests;
