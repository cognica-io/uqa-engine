//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Schedule ALTER categories, preserve written order within them, and propagate inheritable actions through child relations.
use crate::schema::constraints::{
    add_check_constraint, add_foreign_key_constraint, add_not_null_constraint, alter_constraint,
    drop::drop_constraint, set_not_null_constraint, table_constraint_state, validate_constraint,
};
use uqa_sql::{
    ast::{AlterTableAction, AlterTableStmt},
    SQLError, SQLResult,
};
pub mod binding;
mod column_removal;
mod context;
pub mod entry;
pub mod identity;
mod index_constraint;
mod locking;
mod preparation;
mod primary_keys;
mod recursion;
pub mod row_security;
mod type_changes;
pub use context::*;
use recursion::{materialize_recursive_action_names, run_recursive_alter_action};
fn ddl_storage_error(action: &str, error: uqa_storage::StorageBackendError) -> SQLError {
    crate::storage_errors::storage_error(action, &error)
}

fn alter_storage_options(
    context: &crate::schema::publication::SchemaPublicationContext<'_>,
    table: &str,
    set: &[(String, String)],
    reset: &[String],
) -> Result<(), SQLError> {
    let relation =
        uqa_core::RelationIdentity::from_legacy_name(table).map_err(SQLError::Internal)?;
    let storage_error = |error| ddl_storage_error("ALTER TABLE", error);
    let state = context
        .catalog
        .table_state(table)
        .map_err(storage_error)?
        .ok_or_else(|| SQLError::UnknownTable(table.to_owned()))?;
    let mut declaration = state.constraints();
    declaration.storage_options = declaration.storage_options.alter(
        set,
        reset,
        declaration.hierarchy.partition_spec.is_some(),
    )?;
    crate::schema::publication::publish_table_metadata(
        context,
        &relation,
        state.as_ref(),
        declaration,
        |updated| state.publish_storage_options(updated.storage_options),
    )
    .map_err(storage_error)
}

/// `ATExecAddColumn` checks the partition and column name before transforming the declaration. An existing ordinary column with `IF NOT EXISTS` skips its type and clauses entirely.
fn check_added_column_declaration<S: Clone + 'static>(
    context: &TableAlterContext<'_, S>,
    table: &str,
    qualifier: &str,
    action: &mut AlterTableAction,
) -> Result<bool, SQLError> {
    use uqa_sql::schema::table_creation::column_declarations::{
        check_column_declaration, check_serial_array, ColumnDeclarationTarget,
    };
    let AlterTableAction::AddColumn {
        column,
        declaration,
        if_not_exists,
        ..
    } = action
    else {
        return Ok(true);
    };
    let hierarchy = context
        .hierarchy
        .partitions
        .catalog
        .try_table_hierarchy(table)
        .map_err(|error| SQLError::Internal(format!("read table hierarchy: {error}")))?;
    let partitioned = hierarchy.partition_spec.is_some();
    let partition = hierarchy.is_partition();
    if partition {
        return Err(SQLError::Routine {
            sqlstate: "42809".into(),
            message: "cannot add column to a partition".into(),
        });
    }
    uqa_sql::schema::columns::validate_postgres_column_name(&column.name)?;
    if crate::schema::columns::addition::column_exists(
        &context.addition,
        table,
        &column.name,
        *if_not_exists,
    )? {
        context.constraints.notices.push(
            uqa_sql::SQLNotice::notice(format!(
                "column \"{}\" of relation \"{qualifier}\" already exists, skipping",
                column.name
            ))
            .with_sqlstate("42701"),
        );
        return Ok(false);
    }
    check_serial_array(declaration)?;
    column.ty = uqa_sql::type_resolution::resolve_new_column_type(
        context.hierarchy.partitions.types,
        &column.ty,
    )?;
    column.collation_oid = Some(uqa_sql::catalog::collations::declarations::select(
        context.hierarchy.partitions.types,
        &column.ty,
        declaration.collation.as_deref(),
    )?);
    let target = ColumnDeclarationTarget {
        table: qualifier,
        partitioned,
        partition,
    };
    check_column_declaration(declaration, &column.name, target)?;
    Ok(true)
}

pub fn run_alter_table<S: Clone + 'static>(
    context: &TableAlterContext<'_, S>,
    stmt: AlterTableStmt,
) -> Result<SQLResult, SQLError> {
    let mode = uqa_sql::schema::table_alteration::syntax::table_alter_lock_mode(&stmt).into();
    let AlterTableStmt {
        table,
        qualifier,
        if_exists,
        recurse,
        mut actions,
    } = stmt;
    context.constraints.access.ensure_table_owner(&table)?;
    let prepared = preparation::prepare(context, &table, &qualifier, &mut actions, recurse, mode)?;
    let not_null_checks = (!prepared.primary_keys.is_empty())
        .then(|| context.constraints.deferred_rows.defer_not_null());
    let mut rewrites = type_changes::TypeRewrites::capture(
        context,
        &table,
        recurse,
        mode,
        &actions,
        prepared.types,
    )?;
    let _deferred = rewrites.as_ref().map(|_| {
        (
            context.addition.pending_rows.deferral.defer(),
            context.columns.deferred_rows.defer(),
            context.constraints.deferred_rows.defer(),
        )
    });
    let mut actions = actions.into_iter().enumerate().collect::<Vec<_>>();
    if rewrites.is_some() {
        actions.sort_by_key(|(_, action)| {
            uqa_sql::schema::table_alteration::ordering::execution_order(action)
        });
    }
    for (position, mut action) in actions {
        if let AlterTableAction::AlterColumnType { name, ty, .. } = &action {
            rewrites
                .as_mut()
                .ok_or_else(|| SQLError::Internal("type change has no original rows".into()))?
                .apply(context, position, name, ty)?;
            continue;
        }
        if !check_added_column_declaration(context, &table, &qualifier, &mut action)? {
            continue;
        }
        let column_checks = prepare_alter_action(context, &table, recurse, &mut action, mode)?;
        if let (AlterTableAction::AddKeyConstraint { constraint, .. }, Some(required)) =
            (&action, prepared.primary_keys.get(&position))
        {
            primary_keys::add_requirements(
                context, &table, &qualifier, constraint, required, mode,
            )?;
        }
        let target = AlterTableStmt {
            table: table.clone(),
            qualifier: qualifier.clone(),
            if_exists,
            recurse,
            actions: Vec::new(),
        };
        run_recursive_alter_action(context, target.clone(), action)?;
        run_column_constraints(context, &target, column_checks, mode)?;
    }
    let mut checks = not_null_checks.as_ref().map_or_else(
        Vec::new,
        super::columns::rows::NotNullDeferralGuard::take_checks,
    );
    if let Some(rewrites) = rewrites {
        checks.retain(|(table, _)| !rewrites.validates_relation(table));
        rewrites.finish(context)?;
    }
    primary_keys::validate_rows(context, checks)?;
    Ok(SQLResult::empty())
}

fn run_column_constraints<S: Clone + 'static>(
    context: &TableAlterContext<'_, S>,
    target: &AlterTableStmt,
    constraints: Vec<AlterTableAction>,
    mode: crate::row_locks::RelationLockMode,
) -> Result<(), SQLError> {
    for mut action in constraints {
        if matches!(action, AlterTableAction::AddForeignKeyConstraint { .. }) {
            locking::prepare_table_alter_action(
                &context.binding,
                context,
                &target.table,
                target.recurse,
                &mut action,
                mode,
            )?;
        }
        materialize_recursive_action_names(context, &target.table, target.recurse, &mut action)?;
        run_recursive_alter_action(context, target.clone(), action)?;
    }
    Ok(())
}

/// Create the sequence of an added `SERIAL` or identity column once, before the column reaches a child table: a partition draws from its parent's identity sequence and an inheritance child from its parent's `SERIAL` default. Identity is not inherited, so `PostgreSQL` rejects an identity column for a table with inheritance children before it creates anything.
fn prepare_added_column_sequence<S: Clone + 'static>(
    context: &TableAlterContext<'_, S>,
    table: &str,
    recurse: bool,
    column: &mut uqa_sql::ast::ColumnDef,
) -> Result<(), SQLError> {
    let Some(provenance) = column.auto_increment.as_ref() else {
        return Ok(());
    };
    if provenance.is_identity() && recurse {
        let catalog = context.hierarchy.partitions.catalog;
        let partitioned = catalog
            .try_table_hierarchy(table)
            .map_err(SQLError::Internal)?
            .partition_spec
            .is_some();
        if !partitioned && !catalog.direct_hierarchy_children(table)?.is_empty() {
            return Err(SQLError::Routine {
                sqlstate: "42P16".into(),
                message: "cannot recursively add identity column to table that has child tables"
                    .into(),
            });
        }
    }
    crate::schema::columns::addition::create_added_column_sequence(&context.addition, table, column)
}

fn prepare_alter_action<S: Clone + 'static>(
    context: &TableAlterContext<'_, S>,
    table: &str,
    recurse: bool,
    action: &mut AlterTableAction,
    mode: crate::row_locks::RelationLockMode,
) -> Result<Vec<AlterTableAction>, SQLError> {
    if let AlterTableAction::AddColumn { column, .. } = action {
        column.ty = uqa_sql::type_resolution::resolve_declared_column_type(
            context.hierarchy.publication.types,
            &column.ty,
        )?;
        prepare_added_column_sequence(context, table, recurse, column)?;
    }
    materialize_recursive_action_names(context, table, recurse, action)?;
    // Column merging can stop at an existing child column. Its CHECK still has an independent inheritance lifecycle and must reach every supplying edge.
    let mut column_checks = if let AlterTableAction::AddColumn {
        column,
        checks,
        foreign_keys,
        ..
    } = action
    {
        uqa_sql::schema::constraint_changes::take_column_check(column)
            .into_iter()
            .chain(std::mem::take(checks))
            .map(|constraint| AlterTableAction::AddCheckConstraint { constraint })
            .chain(
                std::mem::take(foreign_keys)
                    .into_iter()
                    .map(|constraint| AlterTableAction::AddForeignKeyConstraint { constraint }),
            )
            .collect()
    } else {
        Vec::new()
    };
    locking::prepare_table_alter_action(&context.binding, context, table, recurse, action, mode)?;
    for check in &mut column_checks {
        if matches!(check, AlterTableAction::AddForeignKeyConstraint { .. }) {
            continue;
        }
        locking::prepare_table_alter_action(
            &context.binding,
            context,
            table,
            recurse,
            check,
            mode,
        )?;
    }
    context.binding.locks.prepare_definition_write()?;
    Ok(column_checks)
}

#[expect(
    clippy::too_many_lines,
    reason = "preserves DDL dependency and action order"
)]
fn run_alter_table_action<S: Clone + 'static>(
    context: &TableAlterContext<'_, S>,
    stmt: AlterTableStmt,
    action: AlterTableAction,
    recursing: bool,
    inherited_not_null_name: Option<String>,
) -> Result<(), SQLError> {
    if matches!(&action, AlterTableAction::AddKeyConstraint { .. }) {
        let persistence = context
            .hierarchy
            .catalog
            .table_persistence(&stmt.table)
            .map_err(|error| ddl_storage_error("ALTER TABLE ADD CONSTRAINT", error))?;
        if persistence == Some(uqa_sql::ast::RelationPersistence::Temporary) {
            context.addition.namespace.ensure_temporary_privilege()?;
        } else {
            context
                .addition
                .namespace
                .ensure_existing_create(&stmt.table)?;
        }
    }
    if !matches!(
        action,
        AlterTableAction::RenameColumn { .. }
            | AlterTableAction::RenameTable { .. }
            | AlterTableAction::RenameTrigger { .. }
            | AlterTableAction::RenameConstraint { .. }
            | AlterTableAction::RenameRule { .. }
    ) {
        context
            .constraints
            .access
            .check_relation_use(&stmt.table, "ALTER TABLE")?;
    }
    match action {
        AlterTableAction::ChangeOwner { owner } => {
            context
                .ownership
                .alter_table_role_owner(&stmt.table, &owner)?;
        }
        action @ (AlterTableAction::AddInheritance { .. }
        | AlterTableAction::DropInheritance { .. }
        | AlterTableAction::AttachPartition { .. }
        | AlterTableAction::DetachPartition { .. }) => {
            crate::schema::hierarchy::run_alter_hierarchy_action(
                &context.hierarchy,
                &stmt.table,
                action,
            )?;
        }
        AlterTableAction::AddColumn {
            column,
            key_constraints,
            if_not_exists,
            ..
        } => {
            crate::schema::columns::addition::add_column(
                &context.addition,
                &stmt.table,
                &stmt.qualifier,
                column,
                &key_constraints,
                if_not_exists,
            )?;
        }
        AlterTableAction::AddKeyConstraint { constraint, .. } => {
            crate::schema::constraints::add_key_constraint(
                &context.constraints,
                &stmt.table,
                constraint,
            )?;
        }
        AlterTableAction::AddCheckConstraint { constraint } => {
            add_check_constraint(
                &context.constraints,
                &stmt.table,
                &stmt.qualifier,
                constraint,
            )?;
        }
        AlterTableAction::AddForeignKeyConstraint { constraint } => {
            add_foreign_key_constraint(
                &context.constraints,
                &stmt.table,
                &stmt.qualifier,
                constraint,
            )?;
        }
        AlterTableAction::AddNotNullConstraint {
            name,
            column,
            validated,
            no_inherit,
        } => {
            add_not_null_constraint(
                &context.constraints,
                &stmt.table,
                name,
                &column,
                validated,
                no_inherit,
                !recursing,
            )?;
        }
        AlterTableAction::ValidateConstraint { name } => {
            validate_constraint(&context.constraints, &stmt.table, &name, stmt.recurse)?;
        }
        AlterTableAction::AlterConstraint {
            name,
            enforceability,
            deferrability,
            no_inherit,
        } => {
            alter_constraint(
                &context.constraints,
                &stmt.table,
                &name,
                uqa_sql::schema::constraint_changes::ConstraintAlterOptions {
                    enforceability,
                    deferrability,
                    no_inherit,
                    ancestor: None,
                },
                stmt.recurse,
            )?;
        }
        AlterTableAction::DropConstraint {
            name,
            if_exists,
            cascade,
        } => {
            drop_constraint(
                &context.constraints,
                &stmt.table,
                &name,
                if_exists,
                cascade,
                stmt.recurse,
            )?;
        }
        AlterTableAction::DropColumn {
            name,
            if_exists,
            cascade,
        } => {
            column_removal::drop_column(
                context,
                &stmt.table,
                &name,
                if_exists,
                cascade,
                stmt.recurse,
            )?;
        }
        AlterTableAction::RenameColumn { from, to, .. } => {
            let relation = uqa_core::RelationIdentity::from_legacy_name(&stmt.table)
                .map_err(SQLError::Internal)?;
            let table = context
                .binding
                .authority
                .registry
                .tables()
                .retained(&relation)
                .ok_or_else(|| SQLError::UnknownTable(stmt.table.clone()))?;
            uqa_sql::schema::columns::renamed_column_position(
                &relation.name,
                table.columns().iter().map(|column| column.name.as_str()),
                &from,
                &to,
                uqa_sql::catalog::resolution::RelationKind::Table.has_system_columns(),
            )?;
            context
                .lifecycle
                .rename_column(&stmt.table, &from, &to)
                .map_err(|e| ddl_storage_error("ALTER TABLE RENAME COLUMN", e))?;
        }
        AlterTableAction::RenameTable { to } => {
            let source = uqa_core::RelationIdentity::from_legacy_name(&stmt.table)
                .map_err(SQLError::Internal)?;
            let target = uqa_sql::schema::relation_alteration::relation_rename_target(
                context.binding.names,
                &source,
                &to,
                "ALTER TABLE RENAME",
            )?;
            let indexes = crate::schema::indexes::relocation::prepare_table_indexes(
                &context.schema_moves.indexes,
                &context.schema_moves.creation,
                context.schema_moves.names,
                &source,
                &target,
            )?;
            if !context
                .lifecycle
                .rename_table(&stmt.table, &target.qualified_name(), indexes)
                .map_err(|e| ddl_storage_error("ALTER TABLE RENAME", e))?
            {
                return Err(SQLError::Unsupported(format!(
                    "ALTER TABLE RENAME: rename of `{}` failed",
                    stmt.table
                )));
            }
        }
        AlterTableAction::RenameTrigger { from, to } => {
            context.events.rename_trigger(&stmt.table, &from, &to)?;
        }
        AlterTableAction::RenameConstraint { from, to } => {
            if !crate::schema::constraints::renaming::rename_constraint(
                &context.constraints,
                &stmt.table,
                &from,
                &to,
                stmt.recurse,
            )? {
                context
                    .events
                    .rename_trigger_constraint(&stmt.table, &from, &to)?;
            }
        }
        AlterTableAction::RenameRule { from, to } => {
            context.events.rename_rule(&stmt.table, &from, &to)?;
        }
        AlterTableAction::SetTriggerEnableMode {
            name,
            user_only: _,
            mode,
        } => {
            context
                .events
                .set_trigger_enable_mode(&stmt.table, name.as_deref(), mode)?;
        }
        AlterTableAction::SetRuleEnableMode { name, mode } => {
            context
                .events
                .set_rule_enable_mode(&stmt.table, &name, mode)?;
        }
        AlterTableAction::SetRowSecurity(setting) => {
            row_security::set_flags(&context.constraints.publication, &stmt.table, setting)?;
        }
        AlterTableAction::SetClusterIndex { index } => {
            crate::maintenance::cluster::set_cluster_index(
                &context.schema_moves.indexes,
                &stmt.table,
                index.as_deref(),
            )?;
        }
        AlterTableAction::SetPersistence { persistence } => {
            return Err(SQLError::Unsupported(format!(
                "ALTER TABLE SET {} is not supported for tables",
                match persistence {
                    uqa_sql::ast::RelationPersistence::Permanent => "LOGGED",
                    uqa_sql::ast::RelationPersistence::Unlogged => "UNLOGGED",
                    uqa_sql::ast::RelationPersistence::Temporary => "TEMPORARY",
                }
            )));
        }
        AlterTableAction::SetSchema { schema } => {
            let source = uqa_core::RelationIdentity::from_legacy_name(&stmt.table)
                .map_err(SQLError::Internal)?;
            let catalog = context
                .schema_moves
                .indexes
                .identities
                .catalog
                .current_catalog_snapshot();
            let table = catalog
                .snapshot()
                .tables
                .get(&source)
                .ok_or_else(|| SQLError::UnknownTable(stmt.table.clone()))?;
            if let Some(target) =
                context
                    .schema_moves
                    .target(&source, &schema, table.persistence)?
            {
                let relocation = context
                    .schema_moves
                    .prepare(&source, &target, table.object_id)?;
                relocation.publish_with_table_move(&context.schema_moves, |indexes| {
                    if !context
                        .lifecycle
                        .rename_table(&stmt.table, &target.qualified_name(), indexes)
                        .map_err(|error| ddl_storage_error("ALTER TABLE SET SCHEMA", error))?
                    {
                        return Err(SQLError::Internal(
                            "table disappeared during schema movement".into(),
                        ));
                    }
                    Ok(())
                })?;
            }
        }
        AlterTableAction::AlterStorageOptions { set, reset } => {
            alter_storage_options(&context.constraints.publication, &stmt.table, &set, &reset)?;
        }
        AlterTableAction::SetStatistics { name, target } => {
            if let Some(warning) = crate::schema::columns::alteration::set_statistics(
                &context.columns,
                &stmt.table,
                &name,
                target,
            )? {
                context.constraints.notices.push(warning);
            }
        }
        AlterTableAction::SetDefault { name, default } => {
            crate::schema::columns::alteration::set_default(
                &context.columns,
                &stmt.table,
                &name,
                default,
            )?;
        }
        AlterTableAction::DropDefault { name } => {
            crate::schema::columns::alteration::drop_default(&context.columns, &stmt.table, &name)?;
        }
        AlterTableAction::SetExpression { name, expression } => {
            crate::schema::columns::alteration::set_expression(
                &context.columns,
                &stmt.table,
                &stmt.qualifier,
                &name,
                expression,
            )?;
        }
        AlterTableAction::DropExpression { name, if_exists } => {
            if let Some(notice) = crate::schema::columns::alteration::drop_expression(
                &context.columns,
                &stmt.table,
                &name,
                if_exists,
            )? {
                context.constraints.notices.push(notice);
            }
        }
        AlterTableAction::SetNotNull { name } => {
            set_not_null_constraint(
                &context.constraints,
                &stmt.table,
                &name,
                stmt.recurse,
                !recursing,
                inherited_not_null_name,
            )?;
        }
        AlterTableAction::DropNotNull { name } => {
            let (columns, constraints) = table_constraint_state(&context.constraints, &stmt.table)?;
            let column = uqa_sql::schema::columns::altered_column(&stmt.table, &columns, &name)?;
            // `ATExecDropNotNull`: a partition keeps a column NOT NULL while its parent's is.
            let parent_not_null = match constraints.hierarchy.parents.first() {
                Some(parent) if constraints.hierarchy.partition_bound.is_some() => {
                    let (parent_columns, _) = table_constraint_state(&context.constraints, parent)?;
                    parent_columns
                        .iter()
                        .any(|parent_column| parent_column.name == name && parent_column.not_null)
                }
                _ => false,
            };
            uqa_sql::schema::constraint_changes::not_null_removal::validate_column_removal(
                &stmt.table,
                column,
                parent_not_null,
            )?;
            if let Some(constraint_name) = column.not_null_name.as_deref() {
                drop_constraint(
                    &context.constraints,
                    &stmt.table,
                    constraint_name,
                    false,
                    false,
                    stmt.recurse,
                )?;
            }
        }
        AlterTableAction::AlterColumnType { .. } => {
            return Err(SQLError::Internal(
                "type change bypassed its original-row queue".into(),
            ));
        }
        AlterTableAction::AddIdentity {
            name,
            kind,
            declaration,
        } => identity::add_identity(
            context,
            identity::IdentityTarget {
                table: &stmt.table,
                recurse: stmt.recurse,
                recursing,
            },
            &name,
            kind,
            declaration,
        )?,
        AlterTableAction::SetIdentity {
            name,
            kind,
            repeated_kind,
            sequence,
            error,
        } => identity::set_identity(
            context,
            identity::IdentityTarget {
                table: &stmt.table,
                recurse: stmt.recurse,
                recursing,
            },
            &name,
            kind,
            repeated_kind,
            &sequence,
            error.as_ref(),
        )?,
        AlterTableAction::DropIdentity { name, if_exists } => identity::drop_identity(
            context,
            identity::IdentityTarget {
                table: &stmt.table,
                recurse: stmt.recurse,
                recursing,
            },
            &name,
            if_exists,
        )?,
    }
    Ok(())
}
