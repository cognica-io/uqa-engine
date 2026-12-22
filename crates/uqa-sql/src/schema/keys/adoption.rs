//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve an existing enforcing index into the same declaration used for new keys.

use crate::{
    ast::{ColumnDef, IndexKey, TableKeyConstraint, TableKeyConstraintKind},
    catalog::{
        access_methods::{AccessMethod, BTREE},
        index::{IndexDefinition, IndexKeyMetadata},
    },
    schema::constraint_changes::constraint_error,
    ColumnType, SQLError,
};

pub struct ExistingIndex<'a> {
    pub name: &'a str,
    pub method: AccessMethod,
    pub definition: &'a IndexDefinition,
    pub keys: &'a [IndexKey],
}

impl ExistingIndex<'_> {
    /// The owning table and index are locked for the lifetime of the declaration.
    pub fn bind(
        &self,
        constraint: &mut TableKeyConstraint,
        columns: &[ColumnDef],
        default_class: impl Fn(&ColumnType) -> Result<Option<u32>, SQLError>,
    ) -> Result<(), SQLError> {
        let name = self.name;
        let definition = self.definition;
        if !definition.state.valid() {
            return Err(constraint_error(
                "55000",
                format!(r#"index "{name}" is not valid"#),
            ));
        }
        if !definition.unique {
            return Err(incompatible(format!(r#""{name}" is not a unique index"#)));
        }
        let names = self
            .keys
            .iter()
            .map(IndexKey::column)
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| incompatible(format!(r#"index "{name}" contains expressions"#)))?;
        if definition.predicate.is_some() {
            return Err(incompatible(format!(r#""{name}" is a partial index"#)));
        }
        if self.method != BTREE {
            return Err(constraint_error(
                "42809",
                format!(r#"index "{name}" is not a btree"#),
            ));
        }
        for (position, column) in names.iter().enumerate() {
            let order = definition.column_order.get(position);
            let metadata = IndexKeyMetadata::from_declaration(Some(column), None, order, columns);
            let ty = metadata.ty.ok_or_else(|| {
                SQLError::Internal(format!("index {name} references missing column {column}"))
            })?;
            let expected = default_class(ty)?;
            if order.is_some_and(|order| {
                order.descending
                    || order.nulls_first
                    || order.overrides_collation
                    || order
                        .operator_class_oid
                        .is_some_and(|oid| Some(oid) != expected)
            }) {
                return Err(incompatible(format!(
                    r#"index "{name}" column number {} does not have default sorting behavior"#,
                    position + 1
                )));
            }
        }
        let identity = definition
            .catalog
            .as_ref()
            .ok_or_else(|| SQLError::Internal("enforcing index has no identity".into()))?;
        constraint.index_identity = Some(identity.identity);
        constraint.name.get_or_insert_with(|| name.into());
        constraint.columns = names.into_iter().map(str::to_owned).collect();
        constraint
            .included_columns
            .clone_from(&definition.included_columns);
        constraint.nulls_not_distinct = definition.nulls_not_distinct;
        Ok(())
    }
}

fn incompatible(message: String) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "42809".into(),
        message,
        detail: Some(
            "Cannot create a primary key or unique constraint using such an index.".into(),
        ),
        hint: None,
    }
}

/// Check the primary key restriction after the adopted index takes its new name.
pub fn validate_primary_key(constraint: &TableKeyConstraint) -> Result<(), SQLError> {
    if constraint.kind == TableKeyConstraintKind::PrimaryKey && constraint.nulls_not_distinct {
        return Err(constraint_error(
            "42P16",
            "primary keys cannot use NULLS NOT DISTINCT indexes",
        ));
    }
    Ok(())
}
