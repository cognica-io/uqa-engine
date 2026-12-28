//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation-kind permissions for ALTER TABLE command preparation.

use crate::{
    ast::{AlterTableAction, EventEnableMode, RelationPersistence},
    catalog::resolution::CatalogRelationKind as Kind,
    SQLError,
};

pub(in crate::schema::table_alteration) fn validate_relation_actions(
    local_name: &str,
    kind: Kind,
    actions: &[AlterTableAction],
) -> Result<(), SQLError> {
    for action in actions {
        if let Some((command, targets)) = command_targets(action) {
            if !targets.contains(&kind) {
                return Err(SQLError::Diagnostic {
                    sqlstate: "42809".into(),
                    message: format!(
                        "ALTER action {command} cannot be performed on relation \"{local_name}\""
                    ),
                    detail: Some(kind.unsupported_detail().into()),
                    hint: None,
                });
            }
        }
    }
    Ok(())
}

const TABLES: &[Kind] = &[Kind::Table, Kind::PartitionedTable];
const WITH_FOREIGN: &[Kind] = &[Kind::Table, Kind::PartitionedTable, Kind::ForeignTable];
const WITH_COMPOSITE: &[Kind] = &[
    Kind::Table,
    Kind::PartitionedTable,
    Kind::ForeignTable,
    Kind::CompositeType,
];
const WITH_VIEW: &[Kind] = &[
    Kind::Table,
    Kind::PartitionedTable,
    Kind::ForeignTable,
    Kind::View,
];
const PERSISTENCE: &[Kind] = &[Kind::Table, Kind::Sequence];

/// Command names and target kinds from `alter_table_type_to_string` and `ATSimplePermissions`.
fn command_targets(action: &AlterTableAction) -> Option<(&'static str, &'static [Kind])> {
    use AlterTableAction as Action;

    Some(match action {
        Action::AddColumn { .. } => ("ADD COLUMN", WITH_COMPOSITE),
        Action::DropColumn { .. } => ("DROP COLUMN", WITH_COMPOSITE),
        Action::SetNotNull { .. } => ("ALTER COLUMN ... SET NOT NULL", WITH_FOREIGN),
        Action::DropNotNull { .. } => ("ALTER COLUMN ... DROP NOT NULL", WITH_FOREIGN),
        Action::SetExpression { .. } => ("ALTER COLUMN ... SET EXPRESSION", WITH_FOREIGN),
        Action::DropExpression { .. } => ("ALTER COLUMN ... DROP EXPRESSION", WITH_FOREIGN),
        Action::SetStatistics { .. } => (
            "ALTER COLUMN ... SET STATISTICS",
            &[
                Kind::Table,
                Kind::PartitionedTable,
                Kind::MaterializedView,
                Kind::Index,
                Kind::PartitionedIndex,
                Kind::ForeignTable,
            ],
        ),
        Action::AlterStorageOptions { reset, .. } => (
            if reset.is_empty() { "SET" } else { "RESET" },
            &[
                Kind::Table,
                Kind::PartitionedTable,
                Kind::View,
                Kind::MaterializedView,
                Kind::Index,
            ],
        ),
        Action::AlterColumnType { .. } => ("ALTER COLUMN ... SET DATA TYPE", WITH_COMPOSITE),
        Action::AddKeyConstraint { .. }
        | Action::AddCheckConstraint { .. }
        | Action::AddForeignKeyConstraint { .. }
        | Action::AddNotNullConstraint { .. } => ("ADD CONSTRAINT", WITH_FOREIGN),
        Action::DropConstraint { .. } => ("DROP CONSTRAINT", WITH_FOREIGN),
        Action::AlterConstraint { .. } => ("ALTER CONSTRAINT", TABLES),
        Action::ValidateConstraint { .. } => ("VALIDATE CONSTRAINT", WITH_FOREIGN),
        Action::AddInheritance { .. } => ("INHERIT", WITH_FOREIGN),
        Action::DropInheritance { .. } => ("NO INHERIT", WITH_FOREIGN),
        Action::AttachPartition { .. } => (
            "ATTACH PARTITION",
            &[Kind::PartitionedTable, Kind::PartitionedIndex][..],
        ),
        Action::DetachPartition { finalize: true, .. } => (
            "DETACH PARTITION ... FINALIZE",
            &[Kind::PartitionedTable][..],
        ),
        Action::DetachPartition { .. } => ("DETACH PARTITION", &[Kind::PartitionedTable][..]),
        Action::SetPersistence {
            persistence: RelationPersistence::Permanent,
        } => ("SET LOGGED", PERSISTENCE),
        Action::SetPersistence {
            persistence: RelationPersistence::Unlogged,
        } => ("SET UNLOGGED", PERSISTENCE),
        Action::SetTriggerEnableMode {
            name,
            user_only,
            mode,
        } => (
            trigger_label(*mode, name.is_some(), *user_only),
            WITH_FOREIGN,
        ),
        Action::SetClusterIndex { index: Some(_) } => ("CLUSTER ON", TABLES),
        Action::SetClusterIndex { index: None } => ("SET WITHOUT CLUSTER", TABLES),
        Action::SetRowSecurity(setting) => (setting.command_label(), TABLES),
        Action::SetRuleEnableMode { mode, .. } => (
            match mode {
                EventEnableMode::Origin => "ENABLE RULE",
                EventEnableMode::Disabled => "DISABLE RULE",
                EventEnableMode::Replica => "ENABLE REPLICA RULE",
                EventEnableMode::Always => "ENABLE ALWAYS RULE",
            },
            TABLES,
        ),
        Action::SetDefault { .. } | Action::DropDefault { .. } => {
            ("ALTER COLUMN ... SET DEFAULT", WITH_VIEW)
        }
        Action::AddIdentity { .. } => ("ALTER COLUMN ... ADD IDENTITY", WITH_VIEW),
        Action::SetIdentity { .. } => ("ALTER COLUMN ... SET", WITH_VIEW),
        Action::DropIdentity { .. } => ("ALTER COLUMN ... DROP IDENTITY", WITH_VIEW),
        Action::RenameColumn { .. }
        | Action::RenameConstraint { .. }
        | Action::RenameTable { .. }
        | Action::RenameTrigger { .. }
        | Action::RenameRule { .. }
        | Action::ChangeOwner { .. }
        | Action::SetSchema { .. }
        | Action::SetPersistence {
            persistence: RelationPersistence::Temporary,
        } => return None,
    })
}

fn trigger_label(mode: EventEnableMode, named: bool, user_only: bool) -> &'static str {
    match (mode, named, user_only) {
        (EventEnableMode::Replica, _, _) => "ENABLE REPLICA TRIGGER",
        (EventEnableMode::Always, _, _) => "ENABLE ALWAYS TRIGGER",
        (EventEnableMode::Origin, true, _) => "ENABLE TRIGGER",
        (EventEnableMode::Disabled, true, _) => "DISABLE TRIGGER",
        (EventEnableMode::Origin, false, true) => "ENABLE TRIGGER USER",
        (EventEnableMode::Disabled, false, true) => "DISABLE TRIGGER USER",
        (EventEnableMode::Origin, false, false) => "ENABLE TRIGGER ALL",
        (EventEnableMode::Disabled, false, false) => "DISABLE TRIGGER ALL",
    }
}
