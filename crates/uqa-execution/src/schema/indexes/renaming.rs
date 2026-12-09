//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Rename an already bound index without replacing its identities, edges or physical namespace.

use super::registry::{IndexRegistryChange, IndexRegistryContext};
use crate::schema::constraints::{renaming::rename_constraint, ConstraintAlterContext};
use crate::schema::table_alteration::binding::TableAlterBindingContext;
use crate::storage_errors::storage_error;
use uqa_core::RelationIdentity;
use uqa_sql::catalog::resolution::RelationKind;
use uqa_sql::{schema::relation_alteration::relation_rename_target, SQLError, SQLResult};
use uqa_storage::{StorageBackendError, StorageBackendResult};

/// Publish the two names through their shared durable index row without rewriting the table's key structure.
pub(crate) fn rename_owned_constraint(
    context: &IndexRegistryContext<'_>,
    table: &str,
    owner: [u8; 16],
    new_name: &str,
    columns: Vec<uqa_sql::ast::ColumnDef>,
    constraints: uqa_sql::ast::TableConstraintSet,
) -> StorageBackendResult<()> {
    let catalog = context.identities.catalog.current_catalog_snapshot();
    let row = catalog
        .catalog_indexes()
        .filter(|row| row.table_name == table)
        .find_map(|row| match crate::catalog::index::index_definition(row) {
            Ok(definition) if definition.relationships.owning_constraint == Some(owner) => {
                Some(Ok(row))
            }
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        })
        .transpose()?
        .ok_or_else(|| StorageBackendError::Other("constraint has no owned index".into()))?;
    let mut renamed = row.clone();
    renamed.relation.name = new_name.into();
    IndexRegistryChange::rename(context, row, renamed)?;
    context
        .tables
        .table_state(table)?
        .ok_or_else(|| StorageBackendError::Other("index owner disappeared".into()))?
        .publish_constraints(columns, constraints)?;
    Ok(())
}

pub struct IndexRenameContext<'a> {
    pub registry: IndexRegistryContext<'a>,
    pub constraints: ConstraintAlterContext<'a>,
    pub binding: TableAlterBindingContext<'a>,
}

pub type IndexRenameWrite<'a> =
    Box<dyn FnOnce(&IndexRenameContext<'_>) -> Result<SQLResult, SQLError> + 'a>;

pub trait IndexRenameTransactions {
    fn with_index_rename(&self, write: IndexRenameWrite<'_>) -> Result<SQLResult, SQLError>;
}

/// Rename the public attribute on the locked index and its partitions. Key expressions, table columns and statistic attribute numbers retain their bindings.
pub fn rename_index_attribute(
    context: &IndexRenameContext<'_>,
    name: &str,
    from: &str,
    to: &str,
    recurse: bool,
) -> Result<(), SQLError> {
    let relation = RelationIdentity::from_legacy_name(name).map_err(SQLError::Internal)?;
    context.binding.locks.prepare_definition_write()?;
    let storage = |error: StorageBackendError| storage_error("ALTER TABLE RENAME COLUMN", &error);
    let indexes = context.registry.publication.index_catalog();
    let family =
        super::registry::lifecycle::descendants(indexes.as_ref(), &relation).map_err(storage)?;
    let (root, children) = family
        .split_first()
        .ok_or_else(|| SQLError::UnknownTable(name.into()))?;
    if !recurse && !children.is_empty() {
        return Err(SQLError::Routine {
            sqlstate: "42P16".into(),
            message: format!("inherited column \"{from}\" must be renamed in child tables too"),
        });
    }
    let mut updates = Vec::with_capacity(family.len());
    for row in children.iter().chain(std::iter::once(root)) {
        let identity = crate::catalog::index::index_definition(row)
            .map_err(storage)?
            .catalog
            .ok_or_else(|| SQLError::Internal("index has no catalog identity".into()))?
            .identity
            .object_id;
        let mut current = super::registry::binding::index_identity(
            &context.registry,
            identity,
            crate::row_locks::RelationLockMode::AccessExclusive,
        )
        .map_err(storage)?
        .ok_or_else(|| SQLError::UnknownTable(row.relation.qualified_name()))?;
        crate::schema::relation_alteration::validate_relation_alter_authority(
            &context.binding.authority,
            &context.binding.creation,
            &current.relation,
            RelationKind::Index,
            false,
        )?;
        let keys = uqa_sql::ast::IndexKey::read_stored_uncontrolled(&current.columns_json)?;
        let mut definition = crate::catalog::index::index_definition(&current).map_err(storage)?;
        let mut names = definition.attribute_names(&keys).into_owned();
        let position = uqa_sql::schema::columns::renamed_column_position(
            &current.relation.name,
            names.iter().map(String::as_str),
            from,
            to,
            false,
        )?;
        names[position] = to.into();
        definition.key_names = names;
        current.definition_json = Some(
            serde_json::to_string(&definition)
                .map_err(|error| SQLError::Internal(error.to_string()))?,
        );
        updates.push(current);
    }
    let current = context.registry.publication.index_catalog();
    super::references::PreparedIndexRename::from_updates(&current, updates)
        .and_then(|changes| changes.publish(context.registry.publication))
        .map_err(storage)
}

pub fn rename_bound_index(
    context: &IndexRenameContext<'_>,
    name: &str,
    new_name: &str,
) -> Result<(), SQLError> {
    let relation = RelationIdentity::from_legacy_name(name).map_err(SQLError::Internal)?;
    context.binding.locks.prepare_definition_write()?;
    crate::schema::relation_alteration::validate_relation_alter_authority(
        &context.binding.authority,
        &context.binding.creation,
        &relation,
        RelationKind::Index,
        true,
    )?;
    let target = relation_rename_target(
        context.binding.names,
        &relation,
        new_name,
        "ALTER INDEX RENAME",
    )?;
    context
        .binding
        .creation
        .reserve_name(&target.qualified_name())?;
    let catalog = context
        .registry
        .identities
        .catalog
        .current_catalog_snapshot();
    let row = catalog
        .snapshot()
        .definitions
        .catalog_indexes
        .get(&relation)
        .ok_or_else(|| SQLError::Routine {
            sqlstate: "42P01".into(),
            message: format!("relation \"{}\" does not exist", relation.name),
        })?;
    let definition = crate::catalog::index::index_definition(row)
        .map_err(|error| storage_error("ALTER INDEX RENAME", &error))?;
    if definition.relationships.owning_constraint.is_some() {
        if !rename_constraint(
            &context.constraints,
            &row.table_name,
            &relation.name,
            &target.name,
            false,
        )? {
            return Err(SQLError::Internal(
                "index owning constraint disappeared".into(),
            ));
        }
    } else {
        let mut renamed = row.clone();
        renamed.relation = target;
        IndexRegistryChange::rename(&context.registry, row, renamed)
            .map_err(|error| storage_error("ALTER INDEX RENAME", &error))?;
    }
    Ok(())
}
