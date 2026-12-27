//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind foreign-key declarations, select referenced keys, and validate REFERENCES privileges.
use crate::assignment::columns::{AssignmentColumnCatalog, ColumnCatalogError};
use crate::ast::TableKeyConstraint;
use crate::SQLError;
/// Namespace, key declarations, and REFERENCES checks for one foreign-key declaration.
pub trait ForeignKeyDefinitionCatalog {
    fn resolve_table_reference(&self, name: &str) -> Result<String, SQLError>;
    fn bound_table_name(&self, name: &str) -> Result<Option<String>, SQLError>;
    fn referenceable_keys(
        &self,
        table: &str,
    ) -> Result<Vec<TableKeyConstraint>, ColumnCatalogError>;
    fn ensure_reference_privilege(&self, table: &str, column: &str) -> Result<(), SQLError>;
}
pub struct ForeignKeyDefinitionContext<'a> {
    pub catalog: &'a dyn ForeignKeyDefinitionCatalog,
    pub columns: &'a dyn AssignmentColumnCatalog,
    pub values: &'a dyn crate::expr::SQLValueCatalog,
    pub names: &'a dyn super::indexes::names::IndexNameCatalog,
}
fn ddl_storage_error(action: &str, error: ColumnCatalogError) -> SQLError {
    crate::catalog::errors::storage_error(action, error.as_ref())
}
fn constraint_error(sqlstate: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: sqlstate.into(),
        message: message.into(),
    }
}
pub fn validate_foreign_key_definition(
    context: &ForeignKeyDefinitionContext<'_>,
    table: &str,
    foreign_key: &mut crate::ast::ForeignKey,
) -> Result<(), SQLError> {
    validate_foreign_key_definition_with_local_state(context, table, None, None, foreign_key)
}

pub fn validate_foreign_key_definition_with_local_state(
    context: &ForeignKeyDefinitionContext<'_>,
    table: &str,
    local_columns: Option<&[crate::ast::ColumnDef]>,
    local_keys: Option<&[crate::ast::TableKeyConstraint]>,
    foreign_key: &mut crate::ast::ForeignKey,
) -> Result<(), SQLError> {
    if foreign_key.name.is_none() {
        let relation =
            uqa_core::RelationIdentity::from_legacy_name(table).map_err(SQLError::Internal)?;
        let mut used = context.names.automatic_constraint_names(table)?;
        used.extend(context.names.existing_constraint_names(table)?);
        super::constraint_metadata::assign_foreign_key_name(
            &relation,
            &mut foreign_key.name,
            &foreign_key.local_columns,
            &mut used,
        )
        .map_err(super::constraint_metadata::ConstraintMetadataError::into_sql_error)?;
    }
    foreign_key.ref_table = context
        .catalog
        .resolve_table_reference(&foreign_key.ref_table)?;
    validate_bound_foreign_key_definition_with_local_state(
        context,
        table,
        local_columns,
        local_keys,
        foreign_key,
    )
}

pub fn validate_bound_foreign_key_definition_with_local_state(
    context: &ForeignKeyDefinitionContext<'_>,
    table: &str,
    local_columns: Option<&[crate::ast::ColumnDef]>,
    local_keys: Option<&[crate::ast::TableKeyConstraint]>,
    foreign_key: &mut crate::ast::ForeignKey,
) -> Result<(), SQLError> {
    let stored_columns;
    let columns = if let Some(columns) = local_columns {
        columns
    } else {
        stored_columns = context
            .columns
            .try_describe_table(table)
            .map_err(|error| ddl_storage_error("FOREIGN KEY local table", error))?
            .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
        &stored_columns
    };
    let local_key = key_columns(columns, &foreign_key.local_columns)?;
    let referenced = context
        .catalog
        .bound_table_name(&foreign_key.ref_table)?
        .ok_or_else(|| SQLError::UnknownTable(foreign_key.ref_table.clone()))?;
    let local = context
        .catalog
        .bound_table_name(table)?
        .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
    let referenced_columns = if referenced == local {
        local_columns.map(<[crate::ast::ColumnDef]>::to_vec)
    } else {
        None
    }
    .map(Ok)
    .unwrap_or_else(|| {
        context
            .columns
            .try_describe_table(&referenced)
            .map_err(|error| ddl_storage_error("FOREIGN KEY referenced columns", error))?
            .ok_or_else(|| SQLError::UnknownTable(referenced.clone()))
    })?;
    let referenced_keys = if referenced == local {
        match local_keys {
            Some(keys) => keys.to_vec(),
            None => context
                .catalog
                .referenceable_keys(&referenced)
                .map_err(|error| ddl_storage_error("FOREIGN KEY referenced key", error))?,
        }
    } else {
        context
            .catalog
            .referenceable_keys(&referenced)
            .map_err(|error| ddl_storage_error("FOREIGN KEY referenced key", error))?
    };
    let referenced_name = uqa_core::RelationIdentity::from_legacy_name(&referenced)
        .map_err(SQLError::Internal)?
        .name;
    let primary = if foreign_key.ref_columns.is_empty() {
        let key = referenced_keys
            .iter()
            .find(|key| key.kind == crate::ast::TableKeyConstraintKind::PrimaryKey)
            .ok_or_else(|| {
                constraint_error(
                    "42704",
                    format!("there is no primary key for referenced table \"{referenced_name}\""),
                )
            })?;
        if key.deferrability.is_deferrable() {
            return Err(constraint_error("55000", format!("cannot use a deferrable primary key for referenced table \"{referenced_name}\"")));
        }
        foreign_key.ref_columns.clone_from(&key.columns);
        Some(key)
    } else {
        None
    };
    let parent_key = key_columns(&referenced_columns, &foreign_key.ref_columns)?;
    if foreign_key.local_columns.len() != foreign_key.ref_columns.len() {
        return Err(constraint_error(
            "42830",
            "number of referencing and referenced columns for foreign key disagree",
        ));
    }
    if foreign_key.period {
        super::constraints::validate_foreign_key_with_catalog(
            table,
            columns,
            &referenced,
            &referenced_columns,
            &referenced_keys,
            foreign_key,
            Some(context.values),
        )?;
    }
    let selected = match primary {
        Some(key) => key,
        None => foreign_key_target(&referenced_keys, foreign_key, &referenced_name)?,
    };
    for column in &foreign_key.ref_columns {
        context
            .catalog
            .ensure_reference_privilege(&referenced, column)?;
    }
    validate_key_columns(context, &local_key, &parent_key, foreign_key)?;
    foreign_key.referenced_key.clone_from(&selected.name);
    foreign_key.ref_table = referenced;
    Ok(())
}

/// The referenced side of a foreign key must name each column once.
/// Index order can differ, but expressions and included columns cannot
/// supply a missing key attribute.
pub struct ReferencedColumns<'a>(std::collections::BTreeSet<&'a str>);

impl<'a> ReferencedColumns<'a> {
    pub fn new(columns: &'a [String]) -> Result<Self, SQLError> {
        let names = Self(columns.iter().map(String::as_str).collect());
        if names.0.len() != columns.len() {
            return Err(constraint_error(
                "42830",
                "foreign key referenced-columns list must not contain duplicates",
            ));
        }
        Ok(names)
    }

    pub fn matches<'key>(&self, keys: impl ExactSizeIterator<Item = Option<&'key str>>) -> bool {
        keys.len() == self.0.len()
            && keys
                .collect::<Option<std::collections::BTreeSet<_>>>()
                .is_some_and(|names| names == self.0)
    }
}

/// Match the written columns against all unique keys before diagnosing a
/// deferrable match. A second index on the same columns can be immediate.
fn foreign_key_target<'a>(
    keys: &'a [TableKeyConstraint],
    foreign_key: &crate::ast::ForeignKey,
    table: &str,
) -> Result<&'a TableKeyConstraint, SQLError> {
    let columns = ReferencedColumns::new(&foreign_key.ref_columns)?;
    let mut deferrable = false;
    for key in keys {
        if (foreign_key.period && !key.without_overlaps)
            || !columns.matches(key.columns.iter().map(|column| Some(column.as_str())))
        {
            continue;
        }
        if !key.deferrability.is_deferrable() {
            return Ok(key);
        }
        deferrable = true;
    }
    if deferrable {
        Err(constraint_error(
            "55000",
            format!("cannot use a deferrable unique constraint for referenced table \"{table}\""),
        ))
    } else {
        Err(constraint_error("42830", format!("there is no unique constraint matching given keys for referenced table \"{table}\"")))
    }
}

pub(super) fn validate_column_pairs(
    context: &ForeignKeyDefinitionContext<'_>,
    columns: &[crate::ast::ColumnDef],
    referenced_columns: &[crate::ast::ColumnDef],
    foreign_key: &crate::ast::ForeignKey,
) -> Result<(), SQLError> {
    validate_key_columns(
        context,
        &key_columns(columns, &foreign_key.local_columns)?,
        &key_columns(referenced_columns, &foreign_key.ref_columns)?,
        foreign_key,
    )
}

fn key_columns<'a>(
    columns: &'a [crate::ast::ColumnDef],
    names: &[String],
) -> Result<Vec<&'a crate::ast::ColumnDef>, SQLError> {
    names
        .iter()
        .map(|name| {
            columns
                .iter()
                .find(|column| &column.name == name)
                .ok_or_else(|| missing_foreign_key_column(name))
        })
        .collect()
}

fn validate_key_columns(
    context: &ForeignKeyDefinitionContext<'_>,
    local: &[&crate::ast::ColumnDef],
    parent: &[&crate::ast::ColumnDef],
    foreign_key: &crate::ast::ForeignKey,
) -> Result<(), SQLError> {
    for (local_definition, referenced_definition) in local.iter().zip(parent) {
        crate::semantics::foreign_keys::comparison_type(
            foreign_key,
            local_definition,
            referenced_definition,
            crate::type_resolution::ForeignKeyUse::Definition,
            Some(context.values),
        )?;
        validate_column_collations(
            context.values,
            foreign_key,
            local_definition,
            referenced_definition,
        )?;
    }
    Ok(())
}

fn validate_column_collations(
    catalog: &dyn crate::expr::SQLValueCatalog,
    foreign_key: &crate::ast::ForeignKey,
    local: &crate::ast::ColumnDef,
    parent: &crate::ast::ColumnDef,
) -> Result<(), SQLError> {
    use crate::catalog::collations::{declarations::column_oid, InputCollation};

    let oid = |column| u32::try_from(column_oid(column)).expect("column collation is an OID");
    let (local_oid, parent_oid) = (oid(local), oid(parent));
    if local_oid == parent_oid {
        return Ok(());
    }
    if local_oid == 0 || parent_oid == 0 {
        return Err(SQLError::Routine {
            sqlstate: "XX000".into(),
            message: "key columns are not both collatable".into(),
        });
    }
    InputCollation::new(local_oid, Some(catalog)).with_entry("foreign key", |local_entry| {
        InputCollation::new(parent_oid, Some(catalog)).with_entry("foreign key", |parent_entry| {
            if local_entry.definition.deterministic && parent_entry.definition.deterministic {
                return Ok(());
            }
            let detail = format!(
                "Key columns \"{}\" of the referencing table and \"{}\" of the referenced table have incompatible collations: \"{}\" and \"{}\".  If either collation is nondeterministic, then both collations have to be the same.",
                local.name, parent.name, local_entry.name, parent_entry.name,
            );
            Err(crate::semantics::foreign_keys::incompatible_columns(foreign_key, "42P21", detail))
        })
    })
}

pub fn column_foreign_key(
    column: &crate::ast::ColumnDef,
    reference: &crate::ast::ForeignKeyRef,
) -> crate::ast::ForeignKey {
    crate::ast::ForeignKey {
        referenced_key: reference.referenced_key.clone(),
        referenced_index: reference.referenced_index,
        name: reference.name.clone(),
        object_id: reference.object_id,
        catalog_identity: reference.catalog_identity,
        local_columns: vec![column.name.clone()],
        ref_table: reference.table.clone(),
        ref_columns: reference.column.iter().cloned().collect(),
        on_update: reference.on_update,
        on_delete: reference.on_delete,
        on_delete_set_columns: Vec::new(),
        match_type: reference.match_type,
        enforced: reference.enforced,
        validated: reference.validated,
        deferrable: reference.deferrable,
        initially_deferred: reference.initially_deferred,
        period: reference.period,
        referenced_partitions: reference.referenced_partitions.clone(),
        partition_copy: false,
    }
}

pub fn resolve_foreign_key_parent(
    context: &ForeignKeyDefinitionContext<'_>,
    reference: &str,
) -> Result<(String, Vec<crate::ast::ColumnDef>, Vec<TableKeyConstraint>), SQLError> {
    let canonical = context
        .catalog
        .bound_table_name(reference)?
        .ok_or_else(|| SQLError::UnknownTable(reference.to_string()))?;
    let columns = context
        .columns
        .try_describe_table(&canonical)
        .map_err(|error| SQLError::Internal(format!("describe FOREIGN KEY target: {error}")))?
        .ok_or_else(|| SQLError::UnknownTable(canonical.clone()))?;
    let keys = context
        .catalog
        .referenceable_keys(&canonical)
        .map_err(|error| SQLError::Internal(format!("read FOREIGN KEY target keys: {error}")))?;
    Ok((canonical, columns, keys))
}

/// A foreign key using `PERIOD` supports no referential action but `NO ACTION`; `PostgreSQL` checks the update action before the delete action and names the one it rejects.
pub fn validate_period_foreign_key_actions(
    foreign_key: &crate::ast::ForeignKey,
) -> Result<(), SQLError> {
    if !foreign_key.period {
        return Ok(());
    }
    for (action, clause) in [
        (foreign_key.on_update, "ON UPDATE"),
        (foreign_key.on_delete, "ON DELETE"),
    ] {
        if action != crate::ast::ForeignKeyAction::NoAction {
            return Err(SQLError::Routine {
                sqlstate: "0A000".into(),
                message: format!(
                    "unsupported {clause} action for foreign key constraint using PERIOD"
                ),
            });
        }
    }
    Ok(())
}

fn missing_foreign_key_column(column: &str) -> SQLError {
    constraint_error(
        "42703",
        format!("column \"{column}\" referenced in foreign key constraint does not exist"),
    )
}
