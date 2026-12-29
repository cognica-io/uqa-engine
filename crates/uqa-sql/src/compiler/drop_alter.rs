//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! DROP, ALTER TABLE, and RENAME lowering.

mod columns;
mod domains;
mod identity;

use super::relations::{
    collect_def_elem_options, validate_materialized_view_options, validate_view_options,
};
use super::routines::{compile_drop_function, compile_routine_name_change};
use super::types::{
    compile_foreign_key_action, compile_foreign_key_match, preserve_type_reference,
    validate_foreign_key_set_columns,
};
use super::{
    compile_expr, extract_strings, range_var_name, render_relation_component, AlterTableAction,
    AlterTableStmt, AlterViewAction, AlterViewKind, AlterViewStmt, DropKind, DropStmt, Node,
    NodeEnum, Result, SQLError, Statement, TableKeyConstraint, TableKeyConstraintKind,
};
use crate::ast::{
    AlterSequence, EventEnableMode, ForeignKey, RelationPersistence, SequenceLifecycle, TableCheck,
};

fn trigger_enable_action(command: &pg_query::protobuf::AlterTableCmd) -> Option<AlterTableAction> {
    use pg_query::protobuf::AlterTableType;
    let subtype = command.subtype();
    match subtype {
        AlterTableType::AtEnableTrig
        | AlterTableType::AtEnableAlwaysTrig
        | AlterTableType::AtEnableReplicaTrig
        | AlterTableType::AtDisableTrig => Some(AlterTableAction::SetTriggerEnableMode {
            name: Some(command.name.clone()),
            user_only: false,
            mode: match subtype {
                AlterTableType::AtEnableTrig => EventEnableMode::Origin,
                AlterTableType::AtEnableAlwaysTrig => EventEnableMode::Always,
                AlterTableType::AtEnableReplicaTrig => EventEnableMode::Replica,
                AlterTableType::AtDisableTrig => EventEnableMode::Disabled,
                _ => unreachable!("named trigger modes were matched above"),
            },
        }),
        AlterTableType::AtEnableTrigAll
        | AlterTableType::AtDisableTrigAll
        | AlterTableType::AtEnableTrigUser
        | AlterTableType::AtDisableTrigUser => Some(AlterTableAction::SetTriggerEnableMode {
            name: None,
            user_only: matches!(
                subtype,
                AlterTableType::AtEnableTrigUser | AlterTableType::AtDisableTrigUser
            ),
            mode: if matches!(
                subtype,
                AlterTableType::AtEnableTrigAll | AlterTableType::AtEnableTrigUser
            ) {
                EventEnableMode::Origin
            } else {
                EventEnableMode::Disabled
            },
        }),
        _ => None,
    }
}

pub(super) fn compile_drop(stmt: &pg_query::protobuf::DropStmt) -> Result<Statement> {
    use crate::ast::TextSearchObjectKind::{Configuration, Dictionary};
    use pg_query::protobuf::ObjectType;
    let text_search =
        |kind| super::text_search::drop_objects(kind, stmt).map(Statement::TextSearch);
    let kind = match stmt.remove_type() {
        ObjectType::ObjectPolicy => {
            return super::row_policy::drop_policy(stmt).map(Statement::RowPolicy)
        }
        ObjectType::ObjectTrigger => {
            return super::events::compile_drop_trigger(stmt).map(Statement::DropTrigger)
        }
        ObjectType::ObjectRule => {
            return super::events::compile_drop_rule(stmt).map(Statement::DropRule)
        }
        ObjectType::ObjectTable => DropKind::Table,
        ObjectType::ObjectForeignTable => DropKind::ForeignTable,
        ObjectType::ObjectForeignServer => DropKind::ForeignServer,
        ObjectType::ObjectFdw => DropKind::ForeignWrapper,
        ObjectType::ObjectIndex => DropKind::Index,
        ObjectType::ObjectView => DropKind::View,
        ObjectType::ObjectMatview => DropKind::MaterializedView,
        ObjectType::ObjectSequence => DropKind::Sequence,
        ObjectType::ObjectSchema => DropKind::Schema,
        ObjectType::ObjectDomain => DropKind::Domain,
        ObjectType::ObjectType => DropKind::Type,
        ObjectType::ObjectExtension => {
            return super::extensions::drop_objects(stmt).map(Statement::Extension)
        }
        ObjectType::ObjectPublication => {
            return super::publications::drop_objects(stmt).map(Statement::Publication)
        }
        ObjectType::ObjectStatisticExt => {
            return super::statistics::drop_objects(stmt).map(Statement::Statistics)
        }
        ObjectType::ObjectCollation => {
            return super::collations::drop_objects(stmt).map(Statement::Collation)
        }
        ObjectType::ObjectEventTrigger => {
            return super::event_triggers::drop_objects(stmt).map(Statement::EventTrigger)
        }
        ObjectType::ObjectTsconfiguration => return text_search(Configuration),
        ObjectType::ObjectTsdictionary => return text_search(Dictionary),
        ObjectType::ObjectCast => return super::casts::drop_target(stmt).map(Statement::DropCast),
        ObjectType::ObjectOpclass | ObjectType::ObjectOpfamily => {
            return super::index_support::drop(stmt).map(Statement::IndexSupport)
        }
        ObjectType::ObjectOperator => {
            return super::operator_declarations::drop(stmt).map(Statement::DropOperator)
        }
        ObjectType::ObjectTransform => {
            return super::transforms::drop_target(stmt).map(Statement::DropTransform)
        }
        ObjectType::ObjectFunction => return compile_drop_function(stmt, false),
        ObjectType::ObjectProcedure => return compile_drop_function(stmt, true),
        other => {
            return Err(SQLError::Unsupported(format!(
                "DROP target {other:?} not supported"
            )));
        }
    };
    compile_named_drop(kind, stmt)
}

fn compile_named_drop(kind: DropKind, stmt: &pg_query::protobuf::DropStmt) -> Result<Statement> {
    use pg_query::protobuf::DropBehavior;
    let mut names = Vec::new();
    for object in &stmt.objects {
        let inner = object
            .node
            .as_ref()
            .ok_or_else(|| SQLError::Internal("DROP contains an empty target".into()))?;
        match inner {
            NodeEnum::TypeName(ty) if matches!(kind, DropKind::Domain | DropKind::Type) => {
                names.push(domains::compile_drop_domain_name(ty)?);
            }
            NodeEnum::List(list) => {
                let parts = extract_strings(&list.items)?;
                if parts.is_empty() {
                    return Err(SQLError::Internal("DROP target has no name".into()));
                }
                if matches!(
                    kind,
                    DropKind::Table
                        | DropKind::ForeignTable
                        | DropKind::Index
                        | DropKind::View
                        | DropKind::MaterializedView
                        | DropKind::Sequence
                ) {
                    if parts.len() > 2 {
                        return Err(SQLError::Routine {
                            sqlstate: "42601".into(),
                            message: format!(
                                "improper qualified name (too many dotted names): {}",
                                parts.join(".")
                            ),
                        });
                    }
                    names.push(
                        parts
                            .iter()
                            .map(|part| render_relation_component(part))
                            .collect::<Vec<_>>()
                            .join("."),
                    );
                } else {
                    names.push(parts.last().cloned().unwrap_or_default());
                }
            }
            NodeEnum::String(s) => names.push(s.sval.clone()),
            other => {
                return Err(SQLError::Unsupported(format!(
                    "DROP object node {other:?} not supported"
                )));
            }
        }
    }
    if names.is_empty() {
        return Err(SQLError::Internal("DROP without target name".into()));
    }
    let cascade = matches!(stmt.behavior(), DropBehavior::DropCascade);
    Ok(Statement::Drop(DropStmt {
        kind,
        names,
        if_exists: stmt.missing_ok,
        cascade,
    }))
}

// -------------------------------------------------------------------------
// ALTER TABLE { ADD COLUMN | DROP COLUMN | RENAME COLUMN | RENAME TO }
// -------------------------------------------------------------------------

#[expect(
    clippy::too_many_lines,
    reason = "ordered PostgreSQL lowering preserves syntax and error precedence"
)]
pub(super) fn compile_alter_table(stmt: &pg_query::protobuf::AlterTableStmt) -> Result<Statement> {
    use pg_query::protobuf::{AlterTableType, DropBehavior, ObjectType};
    let relation = stmt
        .relation
        .as_ref()
        .ok_or_else(|| SQLError::Internal("ALTER TABLE without relation".into()))?;
    let table = range_var_name(relation)?;
    let qualifier = relation.relname.clone();
    let if_exists = stmt.missing_ok;
    if stmt.cmds.is_empty() {
        return Err(SQLError::Internal("ALTER TABLE without command".into()));
    }
    if stmt.objtype() == ObjectType::ObjectType {
        return super::composites::compile_composite_attributes(stmt);
    }
    if stmt.objtype() == ObjectType::ObjectSequence {
        let [command] = stmt.cmds.as_slice() else {
            return Err(SQLError::Unsupported(
                "ALTER SEQUENCE SET persistence accepts one action".into(),
            ));
        };
        let Some(NodeEnum::AlterTableCmd(command)) = command.node.as_ref() else {
            return Err(SQLError::Internal(
                "ALTER SEQUENCE SET persistence command body is malformed".into(),
            ));
        };
        let mut alter = AlterSequence {
            name: table,
            if_exists,
            ..AlterSequence::default()
        };
        match command.subtype() {
            AlterTableType::AtSetLogged => {
                alter.persistence = Some(RelationPersistence::Permanent);
            }
            AlterTableType::AtSetUnLogged => {
                alter.persistence = Some(RelationPersistence::Unlogged);
            }
            AlterTableType::AtChangeOwner => {
                let owner = command.newowner.as_ref().ok_or_else(|| {
                    SQLError::Internal("ALTER SEQUENCE OWNER TO without owner".into())
                })?;
                alter.role_owner = Some(super::routines::compile_role_specification(
                    owner,
                    "ALTER SEQUENCE OWNER TO",
                )?);
            }
            other => {
                return Err(SQLError::Unsupported(format!(
                    "ALTER SEQUENCE action {other:?} is not supported"
                )))
            }
        }
        return Ok(Statement::AlterSequence(alter));
    }
    if stmt.objtype() == ObjectType::ObjectForeignTable {
        if let Some(action) = super::foreign_tables::drop_actions(&stmt.cmds) {
            return Ok(Statement::AlterForeignTable(
                crate::ast::AlterForeignTableStmt {
                    name: table,
                    if_exists,
                    action,
                },
            ));
        }
        let mut trigger_actions = Vec::with_capacity(stmt.cmds.len());
        for command in &stmt.cmds {
            let Some(NodeEnum::AlterTableCmd(command)) = command.node.as_ref() else {
                return Err(SQLError::Internal(
                    "ALTER FOREIGN TABLE command body is malformed".into(),
                ));
            };
            let Some(action) = trigger_enable_action(command) else {
                trigger_actions.clear();
                break;
            };
            trigger_actions.push(action);
        }
        if trigger_actions.len() == stmt.cmds.len() {
            return Ok(Statement::AlterTable(AlterTableStmt {
                table,
                qualifier,
                if_exists,
                recurse: false,
                actions: trigger_actions,
            }));
        }
        let [command] = stmt.cmds.as_slice() else {
            return Err(SQLError::Unsupported(
                "ALTER FOREIGN TABLE OWNER TO accepts one action".into(),
            ));
        };
        let Some(NodeEnum::AlterTableCmd(command)) = command.node.as_ref() else {
            return Err(SQLError::Internal(
                "ALTER FOREIGN TABLE command body is malformed".into(),
            ));
        };
        if command.subtype() != AlterTableType::AtChangeOwner {
            return Err(SQLError::Unsupported(format!(
                "ALTER FOREIGN TABLE action {:?} is not supported",
                command.subtype()
            )));
        }
        let owner = command.newowner.as_ref().ok_or_else(|| {
            SQLError::Internal("ALTER FOREIGN TABLE OWNER TO without owner".into())
        })?;
        return Ok(Statement::AlterForeignTable(
            crate::ast::AlterForeignTableStmt {
                name: table,
                if_exists,
                action: crate::ast::AlterForeignTableAction::OwnerTo(
                    super::routines::compile_role_specification(
                        owner,
                        "ALTER FOREIGN TABLE OWNER TO",
                    )?,
                ),
            },
        ));
    }
    if matches!(
        stmt.objtype(),
        ObjectType::ObjectView | ObjectType::ObjectMatview
    ) {
        let [command] = stmt.cmds.as_slice() else {
            return Err(SQLError::Unsupported(
                "ALTER VIEW accepts one action at a time".into(),
            ));
        };
        let inner = command
            .node
            .as_ref()
            .ok_or_else(|| SQLError::Internal("ALTER VIEW command body empty".into()))?;
        let NodeEnum::AlterTableCmd(cmd) = inner else {
            return Err(SQLError::Unsupported(format!(
                "ALTER VIEW command {inner:?}"
            )));
        };
        let kind = match stmt.objtype() {
            ObjectType::ObjectView => AlterViewKind::View,
            ObjectType::ObjectMatview => AlterViewKind::MaterializedView,
            _ => unreachable!("view kinds were checked above"),
        };
        let action = match cmd.subtype() {
            AlterTableType::AtSetRelOptions => {
                let nodes = alter_reloption_nodes(cmd)?;
                let options = collect_def_elem_options(nodes)?;
                let options = match kind {
                    AlterViewKind::View => validate_view_options(
                        options,
                        pg_query::protobuf::ViewCheckOption::NoCheckOption,
                    )?,
                    AlterViewKind::MaterializedView => validate_materialized_view_options(options)?,
                };
                AlterViewAction::Set(options)
            }
            AlterTableType::AtResetRelOptions => {
                let nodes = alter_reloption_nodes(cmd)?;
                AlterViewAction::Reset(collect_reset_reloption_names(nodes, kind)?)
            }
            AlterTableType::AtChangeOwner => {
                let owner = cmd.newowner.as_ref().ok_or_else(|| {
                    SQLError::Internal("ALTER VIEW OWNER TO without owner".into())
                })?;
                AlterViewAction::OwnerTo(super::routines::compile_role_specification(
                    owner,
                    "ALTER VIEW OWNER TO",
                )?)
            }
            other => {
                return Err(SQLError::Unsupported(format!(
                    "ALTER {} action {other:?} is not supported",
                    match kind {
                        AlterViewKind::View => "VIEW",
                        AlterViewKind::MaterializedView => "MATERIALIZED VIEW",
                    }
                )));
            }
        };
        return Ok(Statement::AlterView(AlterViewStmt {
            name: table,
            kind,
            if_exists,
            action,
        }));
    }
    if stmt.objtype() != ObjectType::ObjectTable {
        return Err(SQLError::Unsupported(format!(
            "ALTER target {:?} is not supported",
            stmt.objtype()
        )));
    }
    let mut actions = Vec::with_capacity(stmt.cmds.len());
    for command in &stmt.cmds {
        let inner = command
            .node
            .as_ref()
            .ok_or_else(|| SQLError::Internal("ALTER TABLE command body empty".into()))?;
        let cmd = match inner {
            NodeEnum::AlterTableCmd(c) => c,
            other => {
                return Err(SQLError::Unsupported(format!(
                    "ALTER TABLE command {other:?}"
                )));
            }
        };
        let action = match cmd.subtype() {
            AlterTableType::AtEnableRowSecurity | AlterTableType::AtDisableRowSecurity => {
                AlterTableAction::SetRowSecurity(crate::ast::RowSecuritySetting::Enabled(
                    cmd.subtype() == AlterTableType::AtEnableRowSecurity,
                ))
            }
            AlterTableType::AtForceRowSecurity | AlterTableType::AtNoForceRowSecurity => {
                AlterTableAction::SetRowSecurity(crate::ast::RowSecuritySetting::Forced(
                    cmd.subtype() == AlterTableType::AtForceRowSecurity,
                ))
            }
            AlterTableType::AtClusterOn => AlterTableAction::SetClusterIndex {
                index: Some(cmd.name.clone()),
            },
            AlterTableType::AtDropCluster => AlterTableAction::SetClusterIndex { index: None },
            AlterTableType::AtSetRelOptions | AlterTableType::AtResetRelOptions => {
                let resetting = cmd.subtype() == AlterTableType::AtResetRelOptions;
                let mut set = Vec::new();
                let mut reset = Vec::new();
                for node in alter_reloption_nodes(cmd)? {
                    let option = super::relations::option_element(node)?;
                    if !option.defnamespace.is_empty() {
                        return Err(SQLError::Unsupported(format!(
                            "unsupported table storage options namespace {}",
                            option.defnamespace
                        )));
                    }
                    if resetting {
                        if option.arg.is_some() {
                            return Err(SQLError::Routine {
                                sqlstate: "42601".into(),
                                message: "RESET must not include values for parameters".into(),
                            });
                        }
                        reset.push(option.defname.clone());
                    } else {
                        set.push((
                            option.defname.clone(),
                            super::relations::option_value(option)?,
                        ));
                    }
                }
                AlterTableAction::AlterStorageOptions { set, reset }
            }
            AlterTableType::AtSetLogged => AlterTableAction::SetPersistence {
                persistence: RelationPersistence::Permanent,
            },
            AlterTableType::AtSetUnLogged => AlterTableAction::SetPersistence {
                persistence: RelationPersistence::Unlogged,
            },
            AlterTableType::AtChangeOwner => {
                let owner = cmd.newowner.as_ref().ok_or_else(|| {
                    SQLError::Internal("ALTER TABLE OWNER TO without owner".into())
                })?;
                AlterTableAction::ChangeOwner {
                    owner: super::routines::compile_role_specification(
                        owner,
                        "ALTER TABLE OWNER TO",
                    )?,
                }
            }
            AlterTableType::AtEnableTrig
            | AlterTableType::AtEnableAlwaysTrig
            | AlterTableType::AtEnableReplicaTrig
            | AlterTableType::AtDisableTrig => AlterTableAction::SetTriggerEnableMode {
                name: Some(cmd.name.clone()),
                user_only: false,
                mode: match cmd.subtype() {
                    AlterTableType::AtEnableTrig => EventEnableMode::Origin,
                    AlterTableType::AtEnableAlwaysTrig => EventEnableMode::Always,
                    AlterTableType::AtEnableReplicaTrig => EventEnableMode::Replica,
                    AlterTableType::AtDisableTrig => EventEnableMode::Disabled,
                    _ => unreachable!("trigger enable modes were matched above"),
                },
            },
            AlterTableType::AtEnableRule
            | AlterTableType::AtEnableAlwaysRule
            | AlterTableType::AtEnableReplicaRule
            | AlterTableType::AtDisableRule => AlterTableAction::SetRuleEnableMode {
                name: cmd.name.clone(),
                mode: match cmd.subtype() {
                    AlterTableType::AtEnableRule => EventEnableMode::Origin,
                    AlterTableType::AtEnableAlwaysRule => EventEnableMode::Always,
                    AlterTableType::AtEnableReplicaRule => EventEnableMode::Replica,
                    AlterTableType::AtDisableRule => EventEnableMode::Disabled,
                    _ => unreachable!("rule enable modes were matched above"),
                },
            },
            AlterTableType::AtEnableTrigAll
            | AlterTableType::AtDisableTrigAll
            | AlterTableType::AtEnableTrigUser
            | AlterTableType::AtDisableTrigUser => AlterTableAction::SetTriggerEnableMode {
                name: None,
                user_only: matches!(
                    cmd.subtype(),
                    AlterTableType::AtEnableTrigUser | AlterTableType::AtDisableTrigUser
                ),
                mode: if matches!(
                    cmd.subtype(),
                    AlterTableType::AtEnableTrigAll | AlterTableType::AtEnableTrigUser
                ) {
                    EventEnableMode::Origin
                } else {
                    EventEnableMode::Disabled
                },
            },
            AlterTableType::AtAddInherit | AlterTableType::AtDropInherit => {
                let parent = match cmd
                    .def
                    .as_deref()
                    .and_then(|definition| definition.node.as_ref())
                {
                    Some(NodeEnum::RangeVar(parent)) => range_var_name(parent)?,
                    other => {
                        return Err(SQLError::Internal(format!(
                            "ALTER TABLE inheritance parent has unexpected node {other:?}"
                        )))
                    }
                };
                if cmd.subtype() == AlterTableType::AtAddInherit {
                    AlterTableAction::AddInheritance { parent }
                } else {
                    AlterTableAction::DropInheritance { parent }
                }
            }
            AlterTableType::AtAttachPartition => {
                let partition = match cmd
                    .def
                    .as_deref()
                    .and_then(|definition| definition.node.as_ref())
                {
                    Some(NodeEnum::PartitionCmd(partition)) => partition,
                    other => {
                        return Err(SQLError::Internal(format!(
                            "ATTACH PARTITION has unexpected command node {other:?}"
                        )))
                    }
                };
                let name = partition.name.as_ref().ok_or_else(|| {
                    SQLError::Internal("ATTACH PARTITION without relation".into())
                })?;
                let bound = partition.bound.as_ref().ok_or_else(|| {
                    SQLError::Internal("ATTACH PARTITION without FOR VALUES".into())
                })?;
                AlterTableAction::AttachPartition {
                    partition: range_var_name(name)?,
                    bound: super::hierarchy::compile_partition_bound(bound)?,
                }
            }
            AlterTableType::AtDetachPartition | AlterTableType::AtDetachPartitionFinalize => {
                let partition = match cmd
                    .def
                    .as_deref()
                    .and_then(|definition| definition.node.as_ref())
                {
                    Some(NodeEnum::PartitionCmd(partition)) => partition,
                    other => {
                        return Err(SQLError::Internal(format!(
                            "DETACH PARTITION has unexpected command node {other:?}"
                        )))
                    }
                };
                let name = partition.name.as_ref().ok_or_else(|| {
                    SQLError::Internal("DETACH PARTITION without relation".into())
                })?;
                AlterTableAction::DetachPartition {
                    partition: range_var_name(name)?,
                    concurrently: partition.concurrent,
                    finalize: cmd.subtype() == AlterTableType::AtDetachPartitionFinalize,
                }
            }
            AlterTableType::AtAddColumn => columns::add_column(cmd)?,
            AlterTableType::AtAddConstraint => {
                let def_inner = cmd
                    .def
                    .as_ref()
                    .and_then(|definition| definition.node.as_ref())
                    .ok_or_else(|| {
                        SQLError::Internal("ADD CONSTRAINT without Constraint".into())
                    })?;
                let constraint = match def_inner {
                    NodeEnum::Constraint(constraint) => constraint,
                    other => {
                        return Err(SQLError::Internal(format!(
                            "ADD CONSTRAINT expected Constraint, got {other:?}"
                        )));
                    }
                };
                let name = (!constraint.conname.is_empty()).then(|| constraint.conname.clone());
                match constraint.contype() {
                    pg_query::protobuf::ConstrType::ConstrPrimary
                    | pg_query::protobuf::ConstrType::ConstrUnique => {
                        let kind = if constraint.contype()
                            == pg_query::protobuf::ConstrType::ConstrPrimary
                        {
                            TableKeyConstraintKind::PrimaryKey
                        } else {
                            TableKeyConstraintKind::Unique
                        };
                        let columns = extract_strings(&constraint.keys)?;
                        let using_index = (!constraint.indexname.is_empty())
                            .then(|| constraint.indexname.clone());
                        if columns.is_empty() && using_index.is_none() {
                            return Err(SQLError::TypeMismatch(
                                "PRIMARY KEY / UNIQUE constraint must name at least one column"
                                    .into(),
                            ));
                        }
                        AlterTableAction::AddKeyConstraint {
                            using_index,
                            constraint: TableKeyConstraint {
                                catalog_identity: None,
                                index_identity: None,
                                name,
                                kind,
                                columns,
                                included_columns: extract_strings(&constraint.including)?,
                                nulls_not_distinct: constraint.nulls_not_distinct,
                                without_overlaps: constraint.without_overlaps,
                                partition_copy: false,
                                deferrability: crate::ast::ConstraintDeferrability::new(
                                    constraint.deferrable,
                                    constraint.initdeferred,
                                ),
                            },
                        }
                    }
                    pg_query::protobuf::ConstrType::ConstrCheck => {
                        let raw = constraint.raw_expr.as_deref().ok_or_else(|| {
                            SQLError::Internal("ADD CHECK without expression".into())
                        })?;
                        AlterTableAction::AddCheckConstraint {
                            constraint: TableCheck {
                                catalog_oid: None,
                                name,
                                expr: compile_expr(raw)?,
                                enforced: constraint.is_enforced,
                                validated: constraint.initially_valid,
                                no_inherit: constraint.is_no_inherit,
                                object_id: None,
                                is_local: true,
                                partition_constraint: None,
                            },
                        }
                    }
                    pg_query::protobuf::ConstrType::ConstrForeign => {
                        if constraint.fk_with_period != constraint.pk_with_period {
                            return Err(SQLError::TypeMismatch(
                                "FOREIGN KEY must use PERIOD on both the referencing and referenced key"
                                    .into(),
                            ));
                        }
                        let local_columns = extract_strings(&constraint.fk_attrs)?;
                        let ref_table = constraint
                            .pktable
                            .as_ref()
                            .map(range_var_name)
                            .transpose()?
                            .ok_or_else(|| {
                                SQLError::Internal("FOREIGN KEY without referenced table".into())
                            })?;
                        let ref_columns = extract_strings(&constraint.pk_attrs)?;
                        if local_columns.is_empty()
                            || !ref_columns.is_empty() && local_columns.len() != ref_columns.len()
                        {
                            return Err(SQLError::TypeMismatch(
                                "FOREIGN KEY local and referenced column counts must match".into(),
                            ));
                        }
                        let on_delete_set_columns = extract_strings(&constraint.fk_del_set_cols)?;
                        validate_foreign_key_set_columns(
                            &local_columns,
                            &on_delete_set_columns,
                            &constraint.fk_del_action,
                        )?;
                        let foreign_key = ForeignKey {
                            referenced_key: None,
                            referenced_index: None,
                            name,
                            object_id: None,
                            catalog_identity: None,
                            local_columns,
                            ref_table,
                            ref_columns,
                            on_update: compile_foreign_key_action(&constraint.fk_upd_action)?,
                            on_delete: compile_foreign_key_action(&constraint.fk_del_action)?,
                            on_delete_set_columns,
                            match_type: compile_foreign_key_match(&constraint.fk_matchtype)?,
                            enforced: constraint.is_enforced,
                            validated: constraint.initially_valid,
                            deferrable: constraint.deferrable,
                            initially_deferred: constraint.initdeferred,
                            period: constraint.fk_with_period,
                            referenced_partitions: Vec::new(),
                            partition_copy: false,
                        };
                        crate::schema::foreign_keys::validate_period_foreign_key_actions(
                            &foreign_key,
                        )?;
                        AlterTableAction::AddForeignKeyConstraint {
                            constraint: foreign_key,
                        }
                    }
                    pg_query::protobuf::ConstrType::ConstrNotnull => {
                        let columns = extract_strings(&constraint.keys)?;
                        let [column] = columns.as_slice() else {
                            return Err(SQLError::TypeMismatch(
                                "NOT NULL constraint must name exactly one column".into(),
                            ));
                        };
                        AlterTableAction::AddNotNullConstraint {
                            name,
                            column: column.clone(),
                            validated: constraint.initially_valid,
                            no_inherit: constraint.is_no_inherit,
                        }
                    }
                    other => {
                        return Err(SQLError::Unsupported(format!(
                            "ALTER TABLE ADD CONSTRAINT {other:?} is not supported"
                        )));
                    }
                }
            }
            AlterTableType::AtValidateConstraint => AlterTableAction::ValidateConstraint {
                name: cmd.name.clone(),
            },
            AlterTableType::AtAlterConstraint => {
                let definition = cmd
                    .def
                    .as_ref()
                    .and_then(|definition| definition.node.as_ref())
                    .ok_or_else(|| {
                        SQLError::Internal("ALTER CONSTRAINT without definition".into())
                    })?;
                let NodeEnum::AtalterConstraint(definition) = definition else {
                    return Err(SQLError::Internal(format!(
                        "ALTER CONSTRAINT expected ATAlterConstraint, got {definition:?}"
                    )));
                };
                AlterTableAction::AlterConstraint {
                    name: definition.conname.clone(),
                    enforceability: definition
                        .alter_enforceability
                        .then_some(definition.is_enforced),
                    deferrability: definition
                        .alter_deferrability
                        .then_some((definition.deferrable, definition.initdeferred)),
                    no_inherit: definition
                        .alter_inheritability
                        .then_some(definition.noinherit),
                }
            }
            AlterTableType::AtDropConstraint => AlterTableAction::DropConstraint {
                name: cmd.name.clone(),
                if_exists: cmd.missing_ok,
                cascade: matches!(cmd.behavior(), DropBehavior::DropCascade),
            },
            AlterTableType::AtDropColumn => AlterTableAction::DropColumn {
                name: cmd.name.clone(),
                if_exists: cmd.missing_ok,
                cascade: matches!(cmd.behavior(), DropBehavior::DropCascade),
            },
            AlterTableType::AtSetStatistics => AlterTableAction::SetStatistics {
                name: cmd.name.clone(),
                target: super::statistics::target_value(cmd.def.as_deref())?,
            },
            AlterTableType::AtColumnDefault => {
                if let Some(default) = cmd.def.as_deref() {
                    AlterTableAction::SetDefault {
                        name: cmd.name.clone(),
                        default: compile_expr(default)?,
                    }
                } else {
                    AlterTableAction::DropDefault {
                        name: cmd.name.clone(),
                    }
                }
            }
            AlterTableType::AtSetExpression => {
                let expression = cmd.def.as_deref().ok_or_else(|| {
                    SQLError::Internal("SET EXPRESSION without expression".into())
                })?;
                AlterTableAction::SetExpression {
                    name: cmd.name.clone(),
                    expression: compile_expr(expression)?,
                }
            }
            AlterTableType::AtDropExpression => AlterTableAction::DropExpression {
                name: cmd.name.clone(),
                if_exists: cmd.missing_ok,
            },
            AlterTableType::AtSetNotNull => AlterTableAction::SetNotNull {
                name: cmd.name.clone(),
            },
            AlterTableType::AtDropNotNull => AlterTableAction::DropNotNull {
                name: cmd.name.clone(),
            },
            AlterTableType::AtAlterColumnType => {
                let def_inner = cmd
                    .def
                    .as_ref()
                    .and_then(|d| d.node.as_ref())
                    .ok_or_else(|| SQLError::Internal("ALTER COLUMN TYPE without type".into()))?;
                let (type_name, using) = match def_inner {
                    NodeEnum::ColumnDef(column) => (
                        column.type_name.as_ref().ok_or_else(|| {
                            SQLError::Internal("ALTER COLUMN TYPE without type".into())
                        })?,
                        column
                            .raw_default
                            .as_deref()
                            .map(compile_expr)
                            .transpose()?,
                    ),
                    NodeEnum::TypeName(type_name) => (type_name, None),
                    other => {
                        return Err(SQLError::Internal(format!(
                            "ALTER COLUMN TYPE expected ColumnDef/TypeName, got {other:?}"
                        )));
                    }
                };
                let collation = match def_inner {
                    NodeEnum::ColumnDef(column) => column
                        .coll_clause
                        .as_ref()
                        .map(|clause| super::domains::qualified_name(&clause.collname))
                        .transpose()?,
                    _ => None,
                };
                AlterTableAction::AlterColumnType {
                    collation,
                    name: cmd.name.clone(),
                    ty: preserve_type_reference(type_name, &cmd.name)?,
                    array_dimensions: super::types::declared_dimensions(type_name)?,
                    using,
                }
            }
            AlterTableType::AtAddIdentity => identity::add_identity(cmd)?,
            AlterTableType::AtSetIdentity => identity::set_identity(cmd)?,
            AlterTableType::AtDropIdentity => identity::drop_identity(cmd),
            other => {
                return Err(SQLError::Unsupported(format!(
                    "ALTER TABLE action {other:?}"
                )));
            }
        };
        actions.push(action);
    }
    Ok(Statement::AlterTable(AlterTableStmt {
        table,
        qualifier,
        if_exists,
        recurse: relation.inh,
        actions,
    }))
}

fn alter_reloption_nodes(cmd: &pg_query::protobuf::AlterTableCmd) -> Result<&[Node]> {
    match cmd
        .def
        .as_deref()
        .and_then(|definition| definition.node.as_ref())
    {
        Some(NodeEnum::List(list)) => Ok(&list.items),
        other => Err(SQLError::Internal(format!(
            "ALTER relation options expected a list, got {other:?}"
        ))),
    }
}

fn collect_reset_reloption_names(nodes: &[Node], kind: AlterViewKind) -> Result<Vec<String>> {
    let mut names = Vec::with_capacity(nodes.len());
    let mut seen = std::collections::BTreeSet::new();
    for node in nodes {
        let Some(NodeEnum::DefElem(option)) = node.node.as_ref() else {
            return Err(SQLError::Internal(
                "ALTER relation RESET contains a malformed option".into(),
            ));
        };
        let name = option.defname.to_ascii_lowercase();
        let recognized = match kind {
            AlterViewKind::View => {
                matches!(
                    name.as_str(),
                    "security_barrier" | "security_invoker" | "check_option"
                )
            }
            AlterViewKind::MaterializedView => name == "fillfactor",
        };
        if !recognized {
            return Err(SQLError::Routine {
                sqlstate: "22023".into(),
                message: format!("unrecognized parameter \"{name}\""),
            });
        }
        if !seen.insert(name.clone()) {
            return Err(SQLError::Routine {
                sqlstate: "22023".into(),
                message: format!("parameter \"{name}\" specified more than once"),
            });
        }
        names.push(name);
    }
    Ok(names)
}

pub(super) fn compile_rename(stmt: &pg_query::protobuf::RenameStmt) -> Result<Statement> {
    use pg_query::protobuf::ObjectType;
    if stmt.rename_type() == ObjectType::ObjectRole {
        return Ok(Statement::RenameRole(crate::ast::RenameRoleStmt {
            name: stmt.subname.clone(),
            new_name: stmt.newname.clone(),
        }));
    }
    if stmt.rename_type() == ObjectType::ObjectSchema {
        return Ok(Statement::RenameSchema {
            name: stmt.subname.clone(),
            new_name: stmt.newname.clone(),
        });
    }
    if let Some(routine) = compile_routine_name_change(
        stmt.rename_type(),
        stmt.object.as_deref(),
        &stmt.newname,
        false,
    )? {
        return Ok(routine);
    }
    compile_relation_rename(stmt)
}

fn compile_relation_rename(stmt: &pg_query::protobuf::RenameStmt) -> Result<Statement> {
    use crate::ast::AlterRelationCommand;
    use pg_query::protobuf::ObjectType;

    let relation = stmt
        .relation
        .as_ref()
        .ok_or_else(|| SQLError::Internal("RENAME without relation".into()))?;
    if stmt.rename_type() == ObjectType::ObjectPolicy {
        return Ok(Statement::RowPolicy(crate::ast::RowPolicyStmt {
            table: crate::ast::CatalogObjectName::from(relation),
            name: stmt.subname.clone(),
            action: crate::ast::RowPolicyAction::Rename(stmt.newname.clone()),
        }));
    }
    let table = range_var_name(relation)?;
    let action = match stmt.rename_type() {
        ObjectType::ObjectAttribute => {
            return Ok(super::composites::compile_attribute_rename(stmt, table));
        }
        ObjectType::ObjectColumn => AlterTableAction::RenameColumn {
            from: stmt.subname.clone(),
            to: stmt.newname.clone(),
            command: match stmt.relation_type() {
                ObjectType::ObjectTable => AlterRelationCommand::Table,
                ObjectType::ObjectForeignTable => AlterRelationCommand::ForeignTable,
                ObjectType::ObjectView => AlterRelationCommand::View(AlterViewKind::View),
                ObjectType::ObjectMatview => {
                    AlterRelationCommand::View(AlterViewKind::MaterializedView)
                }
                other => return Err(SQLError::Unsupported(format!("RENAME COLUMN on {other:?}"))),
            },
        },
        ObjectType::ObjectTable => AlterTableAction::RenameTable {
            to: render_relation_component(&stmt.newname),
        },
        ObjectType::ObjectIndex => {
            return Ok(Statement::RenameIndex(crate::ast::RenameIndexStmt {
                name: table,
                new_name: render_relation_component(&stmt.newname),
                if_exists: stmt.missing_ok,
            }));
        }
        ObjectType::ObjectSequence => {
            return Ok(Statement::AlterSequence(AlterSequence {
                name: table,
                if_exists: stmt.missing_ok,
                lifecycle: SequenceLifecycle::RenameTo {
                    name: render_relation_component(&stmt.newname),
                },
                ..AlterSequence::default()
            }));
        }
        ObjectType::ObjectView | ObjectType::ObjectMatview => {
            return Ok(compile_view_rename(
                stmt,
                table,
                stmt.rename_type(),
                AlterViewAction::RenameTo(render_relation_component(&stmt.newname)),
            ));
        }
        ObjectType::ObjectForeignTable => {
            return Ok(Statement::AlterForeignTable(
                crate::ast::AlterForeignTableStmt {
                    name: table,
                    if_exists: stmt.missing_ok,
                    action: crate::ast::AlterForeignTableAction::RenameTo(
                        render_relation_component(&stmt.newname),
                    ),
                },
            ));
        }
        ObjectType::ObjectTrigger => AlterTableAction::RenameTrigger {
            from: stmt.subname.clone(),
            to: stmt.newname.clone(),
        },
        ObjectType::ObjectTabconstraint => AlterTableAction::RenameConstraint {
            from: stmt.subname.clone(),
            to: stmt.newname.clone(),
        },
        ObjectType::ObjectRule => AlterTableAction::RenameRule {
            from: stmt.subname.clone(),
            to: stmt.newname.clone(),
        },
        other => {
            return Err(SQLError::Unsupported(format!(
                "RENAME target {other:?} not supported"
            )));
        }
    };
    Ok(Statement::AlterTable(AlterTableStmt {
        table,
        qualifier: relation.relname.clone(),
        if_exists: stmt.missing_ok,
        recurse: relation.inh,
        actions: vec![action],
    }))
}

fn compile_view_rename(
    stmt: &pg_query::protobuf::RenameStmt,
    name: String,
    kind: pg_query::protobuf::ObjectType,
    action: AlterViewAction,
) -> Statement {
    Statement::AlterView(AlterViewStmt {
        name,
        kind: if kind == pg_query::protobuf::ObjectType::ObjectView {
            AlterViewKind::View
        } else {
            AlterViewKind::MaterializedView
        },
        if_exists: stmt.missing_ok,
        action,
    })
}
