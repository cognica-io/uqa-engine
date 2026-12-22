//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Shared CREATE/ALTER validation for table constraints.

use crate::ast::{ColumnDef, ForeignKey, TableKeyConstraint};
use crate::{ColumnType, SQLError};

mod checks;
pub(crate) use checks::{predicate_row_schema, require_boolean, PredicateRow};
pub mod native;
mod references;
pub use checks::{
    bind_row_policy, bind_stored_check_expression, check_row_schema, check_row_schema_with_control,
    row_policy_schema_with_control, validate_check_expression, validate_check_expression_with_type,
};
pub use references::{check_references, CheckReference};

pub fn validate_foreign_key_definition(
    local_table: &str,
    local_columns: &[ColumnDef],
    parent_table: &str,
    parent_columns: &[ColumnDef],
    parent_keys: &[TableKeyConstraint],
    foreign_key: &ForeignKey,
) -> Result<(), SQLError> {
    validate_foreign_key_with_catalog(
        local_table,
        local_columns,
        parent_table,
        parent_columns,
        parent_keys,
        foreign_key,
        None,
    )
}

pub(super) fn validate_foreign_key_with_catalog(
    local_table: &str,
    local_columns: &[ColumnDef],
    parent_table: &str,
    parent_columns: &[ColumnDef],
    parent_keys: &[TableKeyConstraint],
    foreign_key: &ForeignKey,
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
) -> Result<(), SQLError> {
    if foreign_key.local_columns.is_empty()
        || foreign_key.local_columns.len() != foreign_key.ref_columns.len()
    {
        return Err(invalid_foreign_key(format!(
            "foreign key on relation \"{local_table}\" has mismatched local and referenced columns"
        )));
    }

    let local_key = foreign_key
        .local_columns
        .iter()
        .map(|name| {
            local_columns
                .iter()
                .find(|column| column.name == *name)
                .ok_or_else(|| SQLError::UnknownColumn(format!("{local_table}.{name}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let parent_key = foreign_key
        .ref_columns
        .iter()
        .map(|name| {
            parent_columns
                .iter()
                .find(|column| column.name == *name)
                .ok_or_else(|| SQLError::UnknownColumn(format!("{parent_table}.{name}")))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let target_key = parent_keys.iter().find(|constraint| {
        constraint.columns == foreign_key.ref_columns && constraint.without_overlaps
    });
    if foreign_key.period && target_key.is_none() {
        return Err(invalid_foreign_key(format!(
            "there is no primary key or unique constraint declared WITH WITHOUT OVERLAPS matching the referenced columns for table \"{parent_table}\""
        )));
    }

    if foreign_key.period {
        if foreign_key.local_columns.len() < 2 {
            return Err(invalid_foreign_key(
                "PERIOD foreign key must contain at least one ordinary column and one period column",
            ));
        }
        let local_period = local_key.last().expect("non-empty foreign key");
        let parent_period = parent_key.last().expect("non-empty foreign key");
        if !matches!(
            local_period.ty,
            ColumnType::Range(_) | ColumnType::Multirange(_)
        ) || local_period.ty != parent_period.ty
        {
            return crate::semantics::foreign_keys::incompatible_column_types(
                foreign_key,
                local_period,
                parent_period,
                catalog,
            );
        }
    }

    Ok(())
}

fn invalid_foreign_key(message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: "42830".into(),
        message: message.into(),
    }
}
