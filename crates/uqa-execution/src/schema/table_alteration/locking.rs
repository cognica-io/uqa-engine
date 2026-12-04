//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind referenced and inherited ALTER targets before admitting the definition writer.

use super::{binding::TableAlterBindingContext, TableAlterContext};
use crate::row_locks::{
    binding::{bind_relation, lock_relation_identity, RelationBinding},
    RelationLockMode,
};
use std::collections::BTreeSet;
use uqa_sql::catalog::resolution::RelationKind;
use uqa_sql::{
    ast::{AlterTableAction, PartitionBound},
    schema::constraint_changes::validation::{constraint_validation, ConstraintValidationKind},
    schema::relation_alteration::RelationAlterTarget,
    SQLError,
};

pub(super) fn prepare_table_alter_action<S: Clone + 'static>(
    binding: &TableAlterBindingContext<'_>,
    tables: &TableAlterContext<'_, S>,
    primary: &str,
    recurse: bool,
    action: &mut AlterTableAction,
    mode: RelationLockMode,
) -> Result<(), SQLError> {
    bind_secondary_relations(binding, tables, primary, action)?;
    lock_inherited_action(binding, tables, primary, recurse, action, mode)?;
    bind_key_index(tables, primary, action)
}

fn bind_key_index<S: Clone + 'static>(
    tables: &TableAlterContext<'_, S>,
    table: &str,
    action: &mut AlterTableAction,
) -> Result<(), SQLError> {
    let (name, mode) = match action {
        AlterTableAction::RenameConstraint { from, .. } => {
            (from, RelationLockMode::ShareUpdateExclusive)
        }
        AlterTableAction::DropConstraint { name, .. } => (name, RelationLockMode::AccessExclusive),
        _ => return Ok(()),
    };
    let (_, constraints) =
        crate::schema::constraints::table_constraint_state(&tables.constraints, table)?;
    let Some(owner) = constraints
        .key_constraints
        .iter()
        .find(|key| key.name.as_ref() == Some(name))
        .and_then(|key| key.catalog_identity)
    else {
        return Ok(());
    };
    let registry = &tables.constraints.publication.indexes;
    let catalog = registry.identities.catalog.current_catalog_snapshot();
    let mut identity = None;
    for row in catalog
        .catalog_indexes()
        .filter(|row| row.table_name == table)
    {
        let definition = crate::catalog::index::index_definition(row)
            .map_err(|error| super::ddl_storage_error("constraint index lock", error))?;
        if definition.relationships.owning_constraint == Some(owner.object_id) {
            identity = definition.catalog.map(|catalog| catalog.identity.object_id);
            break;
        }
    }
    let identity =
        identity.ok_or_else(|| SQLError::Internal("constraint has no owned index".into()))?;
    let current =
        crate::schema::indexes::registry::binding::index_identity(registry, identity, mode)
            .map_err(|error| super::ddl_storage_error("constraint index lock", error))?
            .ok_or_else(|| SQLError::Internal("constraint index disappeared".into()))?;
    *name = current.relation.name;
    Ok(())
}

fn bind_secondary_relations<S: Clone + 'static>(
    binding: &TableAlterBindingContext<'_>,
    tables: &TableAlterContext<'_, S>,
    primary: &str,
    action: &mut AlterTableAction,
) -> Result<(), SQLError> {
    match action {
        AlterTableAction::AddForeignKeyConstraint { constraint } => {
            constraint.ref_table = bind_secondary_table(
                binding,
                &constraint.ref_table,
                RelationLockMode::ShareRowExclusive,
                false,
            )?;
        }
        AlterTableAction::AddColumn { column, .. } => {
            let exists = tables
                .addition
                .state
                .has_column(primary, &column.name)
                .map_err(|error| super::ddl_storage_error("ALTER TABLE column locks", error))?;
            if let Some(reference) = column.references.as_mut().filter(|_| !exists) {
                reference.table = bind_secondary_table(
                    binding,
                    &reference.table,
                    RelationLockMode::ShareRowExclusive,
                    false,
                )?;
            }
        }
        AlterTableAction::AddInheritance { parent } => {
            *parent = bind_secondary_table(
                binding,
                parent,
                RelationLockMode::ShareUpdateExclusive,
                true,
            )?;
            lock_alter_children(binding, primary, RelationLockMode::AccessShare, |parent| {
                direct_children(tables, parent)
            })?;
        }
        AlterTableAction::DropInheritance { parent } => {
            *parent = bind_secondary_table(binding, parent, RelationLockMode::AccessShare, false)?;
        }
        AlterTableAction::AttachPartition { partition, .. } => {
            *partition =
                bind_secondary_table(binding, partition, RelationLockMode::AccessExclusive, true)?;
            lock_partition_subtree(binding, tables, partition)?;
            for child in direct_children(tables, primary)? {
                let hierarchy = tables
                    .hierarchy
                    .partitions
                    .catalog
                    .try_table_hierarchy(&child)
                    .map_err(SQLError::Internal)?;
                if matches!(hierarchy.partition_bound, Some(PartitionBound::Default)) {
                    lock_partition_subtree(binding, tables, &child)?;
                }
            }
        }
        AlterTableAction::DetachPartition { partition, .. } => {
            *partition =
                bind_secondary_table(binding, partition, RelationLockMode::AccessExclusive, false)?;
            lock_partition_subtree(binding, tables, partition)?;
        }
        AlterTableAction::ValidateConstraint { name } => {
            lock_validation_reference(binding, tables, primary, name)?;
        }
        AlterTableAction::AlterConstraint {
            name,
            enforceability: Some(enforced),
            ..
        } => {
            lock_enforceability_reference(binding, tables, primary, name, *enforced)?;
        }
        _ => {}
    }
    Ok(())
}

fn lock_validation_reference<S: Clone + 'static>(
    binding: &TableAlterBindingContext<'_>,
    tables: &TableAlterContext<'_, S>,
    primary: &str,
    name: &str,
) -> Result<(), SQLError> {
    let (columns, constraints) =
        crate::schema::constraints::table_constraint_state(&tables.constraints, primary)?;
    let target = constraint_validation(primary, name, &columns, &constraints)?;
    // A derived constraint validates the referencing rows against its referenced partition.
    let partition = match (target.validated, target.kind) {
        (false, ConstraintValidationKind::ReferencedPartition { partition }) => Some(
            binding
                .catalog
                .table_name(partition)
                .ok_or_else(|| SQLError::Internal("referenced partition disappeared".into()))?,
        ),
        _ => None,
    };
    let target = match (&partition, target.kind) {
        (Some(partition), _) => {
            uqa_sql::schema::constraint_changes::validation::ConstraintValidation {
                kind: ConstraintValidationKind::ForeignKey {
                    referenced_table: partition,
                },
                validated: false,
            }
        }
        _ => target,
    };
    if let (false, ConstraintValidationKind::ForeignKey { referenced_table }) =
        (target.validated, target.kind)
    {
        let identity = binding
            .catalog
            .relation_object_id(referenced_table)?
            .ok_or_else(|| SQLError::UnknownTable(referenced_table.to_string()))?;
        lock_relation_identity(
            binding.catalog,
            binding.locks,
            referenced_table.to_string(),
            identity,
            RelationLockMode::RowShare,
            false,
        )?
        .ok_or_else(|| SQLError::UnknownTable(referenced_table.to_string()))?;
    }
    Ok(())
}

/// A foreign key whose enforceability changes creates or drops the triggers of the table it references and of that table's partitions, which `PostgreSQL` locks `ShareRowExclusive` to create them and `AccessExclusive` to drop them.
fn lock_enforceability_reference<S: Clone + 'static>(
    binding: &TableAlterBindingContext<'_>,
    tables: &TableAlterContext<'_, S>,
    primary: &str,
    name: &str,
    enforced: bool,
) -> Result<(), SQLError> {
    let (columns, constraints) =
        crate::schema::constraints::table_constraint_state(&tables.constraints, primary)?;
    let Some(location) =
        uqa_sql::schema::constraint_changes::find_constraint(&columns, &constraints, name)
    else {
        return Ok(());
    };
    let (referenced_table, current) = match location {
        uqa_sql::schema::constraint_changes::ConstraintLocation::ColumnForeignKey(index) => {
            let Some(reference) = columns[index].references.as_ref() else {
                return Ok(());
            };
            (reference.table.clone(), reference.enforced)
        }
        uqa_sql::schema::constraint_changes::ConstraintLocation::TableForeignKey(index) => (
            constraints.foreign_keys[index].ref_table.clone(),
            constraints.foreign_keys[index].enforced,
        ),
        _ => return Ok(()),
    };
    if current == enforced {
        return Ok(());
    }
    let mode = if enforced {
        RelationLockMode::ShareRowExclusive
    } else {
        RelationLockMode::AccessExclusive
    };
    let referenced = bind_secondary_table(binding, &referenced_table, mode, false)?;
    let partitioned = tables
        .hierarchy
        .partitions
        .catalog
        .try_table_hierarchy(&referenced)
        .map_err(SQLError::Internal)?
        .partition_spec
        .is_some();
    if partitioned {
        lock_alter_children(binding, &referenced, mode, |parent| {
            direct_children(tables, parent)
        })?;
    }
    Ok(())
}

fn bind_secondary_table(
    context: &TableAlterBindingContext<'_>,
    requested: &str,
    mode: RelationLockMode,
    require_owner: bool,
) -> Result<String, SQLError> {
    let binding = bind_relation(
        context.locks,
        mode,
        false,
        || {
            let target = RelationAlterTarget::resolve(
                context.names.resolve_relation_kind(requested)?,
                requested,
                false,
                &mut |_| {},
            )?
            .ok_or_else(|| SQLError::Internal("required ALTER relation has no target".into()))?;
            Ok(Some(RelationBinding {
                object_id: context.catalog.relation_object_id(&target.canonical)?,
                name: target.canonical.clone(),
                value: target,
            }))
        },
        |binding| {
            let target = &binding.value;
            if require_owner {
                crate::schema::relation_alteration::validate_relation_alter_authority(
                    &context.authority,
                    &context.creation,
                    &target.relation,
                    target.kind,
                    false,
                )?;
            }
            target.require_kind(RelationKind::Table)
        },
    )?
    .ok_or_else(|| SQLError::Internal("required ALTER relation disappeared".into()))?;
    Ok(binding.name)
}

fn lock_partition_subtree<S: Clone + 'static>(
    context: &TableAlterBindingContext<'_>,
    tables: &TableAlterContext<'_, S>,
    root: &str,
) -> Result<(), SQLError> {
    let Some(identity) = context.catalog.relation_object_id(root)? else {
        return Ok(());
    };
    let Some(current) = lock_relation_identity(
        context.catalog,
        context.locks,
        root.to_string(),
        identity,
        RelationLockMode::AccessExclusive,
        false,
    )?
    else {
        return Ok(());
    };
    lock_alter_children(
        context,
        &current,
        RelationLockMode::AccessExclusive,
        |parent| direct_children(tables, parent),
    )
}

fn lock_inherited_action<S: Clone + 'static>(
    context: &TableAlterBindingContext<'_>,
    tables: &TableAlterContext<'_, S>,
    root: &str,
    recurse: bool,
    action: &AlterTableAction,
    mode: RelationLockMode,
) -> Result<(), SQLError> {
    let all_descendants = locks_all_descendants(tables, root, recurse, action)?;
    if !all_descendants && !recurse {
        return Ok(());
    }
    lock_alter_children(context, root, mode, |parent| {
        if all_descendants {
            direct_children(tables, parent)
        } else if matches!(
            action,
            AlterTableAction::AddColumn { .. } | AlterTableAction::SetNotNull { .. }
        ) {
            super::recursion::recursive_alter_children(tables, parent, recurse, action)
        } else {
            Ok(Vec::new())
        }
    })
}

pub(super) fn lock_direct_children<S: Clone + 'static>(
    tables: &TableAlterContext<'_, S>,
    parent: &str,
    mode: RelationLockMode,
) -> Result<Vec<String>, SQLError> {
    let binding = &tables.binding;
    let mut retained = Vec::new();
    for name in direct_children(tables, parent)? {
        let Some(identity) = binding.catalog.relation_object_id(&name)? else {
            continue;
        };
        if let Some(current) =
            lock_relation_identity(binding.catalog, binding.locks, name, identity, mode, false)?
        {
            retained.push(current);
        }
    }
    Ok(retained)
}

/// Enumerate the current children by their durable catalog OIDs, including after a lock wait.
pub(super) fn direct_children<S: Clone + 'static>(
    tables: &TableAlterContext<'_, S>,
    parent: &str,
) -> Result<Vec<String>, SQLError> {
    let mut children = tables
        .hierarchy
        .partitions
        .catalog
        .direct_hierarchy_children(parent)?
        .into_iter()
        .map(|name| {
            let oid = tables.binding.catalog.relation_catalog_oid(&name)?;
            Ok((oid, name))
        })
        .collect::<Result<Vec<_>, SQLError>>()?;
    children.sort_unstable();
    Ok(children.into_iter().map(|(_, name)| name).collect())
}

fn lock_alter_children(
    context: &TableAlterBindingContext<'_>,
    root: &str,
    mode: RelationLockMode,
    mut children: impl FnMut(&str) -> Result<Vec<String>, SQLError>,
) -> Result<(), SQLError> {
    let mut pending = std::collections::VecDeque::from([root.to_string()]);
    let mut retained = BTreeSet::new();
    while let Some(parent) = pending.pop_front() {
        // Enumerate below each locked parent after refreshing: a wait may have admitted a new child before this lock was acquired.
        let targets = children(&parent)?
            .into_iter()
            .map(|name| {
                context
                    .catalog
                    .relation_object_id(&name)
                    .map(|id| id.map(|id| (name, id)))
            })
            .collect::<Result<Vec<_>, _>>()?;
        for (name, identity) in targets.into_iter().flatten() {
            if !retained.insert(identity) {
                continue;
            }
            if let Some(current) =
                lock_relation_identity(context.catalog, context.locks, name, identity, mode, false)?
            {
                pending.push_back(current);
            }
        }
    }
    Ok(())
}

fn locks_all_descendants<S: Clone + 'static>(
    context: &TableAlterContext<'_, S>,
    parent: &str,
    recurse: bool,
    action: &AlterTableAction,
) -> Result<bool, SQLError> {
    if recurse && matches!(action, AlterTableAction::AddKeyConstraint { .. }) {
        return Ok(true);
    }
    if matches!(
        action,
        AlterTableAction::DropConstraint { .. }
            | AlterTableAction::RenameColumn { .. }
            | AlterTableAction::DropColumn { .. }
    ) && context
        .hierarchy
        .partitions
        .catalog
        .try_table_hierarchy(parent)
        .map_err(SQLError::Internal)?
        .partition_spec
        .is_some()
    {
        return Ok(true);
    }
    // ALTER CONSTRAINT of a partitioned table alters the copies on every partition; ONLY fails before reaching them.
    if matches!(action, AlterTableAction::AlterConstraint { .. }) {
        return Ok(recurse
            && context
                .hierarchy
                .partitions
                .catalog
                .try_table_hierarchy(parent)
                .map_err(SQLError::Internal)?
                .partition_spec
                .is_some());
    }
    // PostgreSQL prepares ADD CONSTRAINT by locking every inheritor before execution can merge a constraint or stop its propagation with NO INHERIT.
    if matches!(
        action,
        AlterTableAction::AddCheckConstraint { .. }
            | AlterTableAction::AddNotNullConstraint { .. }
            | AlterTableAction::AddForeignKeyConstraint { .. }
    ) {
        return Ok(recurse);
    }
    if let AlterTableAction::ValidateConstraint { name } = action {
        let (columns, constraints) =
            crate::schema::constraints::table_constraint_state(&context.constraints, parent)?;
        let validation = constraint_validation(parent, name, &columns, &constraints)?;
        // An unvalidated foreign key of a partitioned table validates the copies on its partitions, as `QueueFKConstraintValidation` opens each of them.
        let partition_foreign_key = !validation.validated
            && matches!(validation.kind, ConstraintValidationKind::ForeignKey { .. })
            && context
                .hierarchy
                .partitions
                .catalog
                .try_table_hierarchy(parent)
                .map_err(SQLError::Internal)?
                .partition_spec
                .is_some();
        return Ok(validation.requires_descendants() || partition_foreign_key);
    }
    if let AlterTableAction::RenameConstraint { from: name, .. } = action {
        let (columns, constraints) =
            crate::schema::constraints::table_constraint_state(&context.constraints, parent)?;
        return Ok(
            uqa_sql::schema::constraint_changes::inheritance::InheritedConstraint::find(
                &columns,
                &constraints,
                name,
            )
            .is_some_and(|constraint| !constraint.no_inherit && recurse),
        );
    }
    Ok(false)
}
