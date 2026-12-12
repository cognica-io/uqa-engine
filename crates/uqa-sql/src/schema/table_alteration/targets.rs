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
use crate::catalog::resolution::CatalogRelationKind;
use crate::{
    ast::{AlterForeignTableStmt, AlterSequence, AlterTableAction, AlterTableStmt, AlterViewStmt},
    catalog::resolution::RelationResolution,
    schema::relation_alteration::RelationAlterTarget,
    SQLError,
};
use uqa_core::RelationIdentity;

pub enum BoundTableAlteration {
    Table(AlterTableStmt),
    Sequence(AlterSequence),
    View(AlterViewStmt),
    ForeignTable(AlterForeignTableStmt),
    ForeignAttributeRename {
        relation: RelationIdentity,
        from: String,
        to: String,
    },
    IndexRename {
        relation: RelationIdentity,
        new_name: String,
    },
    IndexAttributeRename {
        relation: RelationIdentity,
        from: String,
        to: String,
        recurse: bool,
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

pub fn bind_table_alteration<K: Into<CatalogRelationKind>>(
    target: RelationAlterTarget<K>,
    mut statement: AlterTableStmt,
) -> Result<BoundTableAlteration, SQLError> {
    let RelationAlterTarget {
        canonical,
        relation,
        kind,
    } = target;
    let kind = kind.into();
    if matches!(
        kind,
        CatalogRelationKind::Index
            | CatalogRelationKind::PartitionedIndex
            | CatalogRelationKind::Sequence
            | CatalogRelationKind::ForeignTable
    ) {
        super::syntax::validate_relation_actions(&relation.name, kind, &statement.actions)?;
    }
    if matches!(
        kind,
        CatalogRelationKind::Index | CatalogRelationKind::PartitionedIndex
    ) {
        match statement.actions.as_slice() {
            [AlterTableAction::RenameColumn { from, to, .. }] => {
                return Ok(BoundTableAlteration::IndexAttributeRename {
                    relation,
                    from: from.clone(),
                    to: to.clone(),
                    recurse: statement.recurse,
                });
            }
            [AlterTableAction::RenameTable { to }] => {
                return Ok(BoundTableAlteration::IndexRename {
                    relation,
                    new_name: to.clone(),
                });
            }
            _ => {}
        }
    }
    let bound = match kind {
        CatalogRelationKind::Table | CatalogRelationKind::PartitionedTable => {
            statement.table = canonical;
            BoundTableAlteration::Table(statement)
        }
        CatalogRelationKind::Sequence => BoundTableAlteration::Sequence(
            alter_sequence_from_table_syntax(&canonical, &statement)?,
        ),
        CatalogRelationKind::ForeignTable => {
            if let [AlterTableAction::RenameColumn { from, to, .. }] = statement.actions.as_slice()
            {
                return Ok(BoundTableAlteration::ForeignAttributeRename {
                    relation,
                    from: from.clone(),
                    to: to.clone(),
                });
            }
            match alter_foreign_table_from_table_syntax(&canonical, &statement)? {
                Some(change) => BoundTableAlteration::ForeignTable(change),
                None => BoundTableAlteration::ForeignTableEvents {
                    name: canonical,
                    actions: statement.actions,
                },
            }
        }
        CatalogRelationKind::View | CatalogRelationKind::MaterializedView => {
            let view_kind = if kind == CatalogRelationKind::View {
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
        CatalogRelationKind::CompositeType => {
            return Err(SQLError::Diagnostic {
                sqlstate: "42809".into(),
                message: format!("\"{}\" is a composite type", relation.name),
                detail: None,
                hint: Some("Use ALTER TYPE instead.".into()),
            });
        }
        _ => {
            return Err(SQLError::Routine {
                sqlstate: "42809".into(),
                message: format!(
                    "ALTER TABLE: relation `{canonical}` is a {}, not a table",
                    kind.description()
                ),
            });
        }
    };
    Ok(bound)
}

#[cfg(test)]
mod tests;
