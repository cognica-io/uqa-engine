//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Foreign-key comparison types, null matching, and normalized key values.
use crate::{
    ast::{ColumnDef, ForeignKey, ForeignKeyMatch},
    catalog::collations::KeyCollations,
    semantics::partition::PartitionCatalog,
    type_resolution::ForeignKeyUse,
    ColumnType, ResultRow as Document, SQLError,
};
use uqa_core::Value;
fn dml_storage_error(action: &str, error: impl std::fmt::Display) -> SQLError {
    SQLError::Internal(format!("{action} failed in storage backend: {error}"))
}

pub struct ForeignKeyLookup {
    pub values: Vec<Value>,
    pub comparison: ForeignKeyComparison,
}

pub struct ForeignKeyComparison {
    pub comparison_types: Vec<ColumnType>,
    pub equality_collations: KeyCollations,
    /// Stored key carriers retain each side's declared input identity before comparison coercion.
    pub local_types: Vec<ColumnType>,
    pub referenced_types: Vec<ColumnType>,
    pub exact_reference_lookup: bool,
    /// Whether child index equality has the same operand types as the FK comparison.
    pub exact_local_lookup: bool,
}

#[cfg(test)]
mod tests;

impl ForeignKeyComparison {
    pub fn normalize(&self, values: Vec<Value>) -> Result<Vec<Value>, SQLError> {
        normalize_foreign_key_values(values, &self.comparison_types)
    }

    pub fn normalize_local(&self, values: Vec<Value>) -> Result<Vec<Value>, SQLError> {
        normalize_typed_values(values, &self.local_types, &self.comparison_types)
    }

    pub fn normalize_referenced(&self, values: Vec<Value>) -> Result<Vec<Value>, SQLError> {
        normalize_typed_values(values, &self.referenced_types, &self.comparison_types)
    }
}

pub fn foreign_key_relation_name(table: &str) -> String {
    uqa_core::RelationIdentity::from_legacy_name(table)
        .map_or_else(|_| table.to_string(), |relation| relation.name)
}

/// A foreign key that reached enforcement already owns its catalog name.
pub fn foreign_key_name(key: &ForeignKey) -> Result<&str, SQLError> {
    key.name
        .as_deref()
        .ok_or_else(|| SQLError::Internal("enforced foreign key has no catalog name".into()))
}

pub fn foreign_key_lookup_values(
    catalog: &dyn PartitionCatalog,
    table: &str,
    fk: &ForeignKey,
    document: &Document,
) -> Result<Option<ForeignKeyLookup>, SQLError> {
    let comparison = foreign_key_comparison_types(catalog, table, fk)?;
    Ok(foreign_key_values(table, fk, document, &comparison)?
        .map(|values| ForeignKeyLookup { values, comparison }))
}

/// The normalized values of the foreign key that the row of `table` holds, or `None` when NULLs exempt the row: any NULL under `MATCH SIMPLE`, all of them under `MATCH FULL`, which rejects a key that mixes NULLs with values as `RI_FKey_check` does.
pub fn foreign_key_values(
    table: &str,
    fk: &ForeignKey,
    document: &Document,
    comparison: &ForeignKeyComparison,
) -> Result<Option<Vec<Value>>, SQLError> {
    let local_values: Vec<Value> = fk
        .local_columns
        .iter()
        .map(|c| document.get(c).cloned().unwrap_or(Value::Null))
        .collect();
    let null_count = local_values
        .iter()
        .filter(|value| matches!(value, Value::Null))
        .count();
    if null_count == 0 {
        if local_values.len() != fk.ref_columns.len() {
            return Err(SQLError::Internal(
                "FOREIGN KEY local and referenced column counts diverged after validation".into(),
            ));
        }
        return comparison.normalize_local(local_values).map(Some);
    }
    match fk.match_type {
        ForeignKeyMatch::Simple => Ok(None),
        ForeignKeyMatch::Full if null_count == local_values.len() => Ok(None),
        ForeignKeyMatch::Full => {
            let name = foreign_key_name(fk)?;
            Err(SQLError::Diagnostic {
                sqlstate: "23503".into(),
                message: format!(
                    "insert or update on table \"{}\" violates foreign key constraint \"{}\"",
                    foreign_key_relation_name(table),
                    name
                ),
                detail: Some(
                    "MATCH FULL does not allow mixing of null and nonnull key values.".into(),
                ),
                hint: None,
            }
            .on_table_constraint(table, name))
        }
    }
}

pub(crate) fn comparison_type(
    key: &ForeignKey,
    local: &ColumnDef,
    parent: &ColumnDef,
    usage: ForeignKeyUse,
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
) -> Result<ColumnType, SQLError> {
    let Some(comparison) = crate::type_resolution::matching_foreign_key_operand_type(
        &local.ty,
        &parent.ty,
        usage,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?
    else {
        return incompatible_column_types(key, local, parent, catalog);
    };
    Ok(comparison
        .into_uncontrolled()
        .expect("uncontrolled foreign-key type"))
}

pub(crate) fn incompatible_column_types<T>(
    key: &ForeignKey,
    local: &ColumnDef,
    parent: &ColumnDef,
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
) -> Result<T, SQLError> {
    let type_name = |ty: &ColumnType| -> Result<String, SQLError> {
        if let Some(catalog) = catalog {
            let oid = crate::catalog::type_metadata::pg_type_oid(ty);
            if let Some(name) = catalog.value_regtype_output(&ColumnType::Regtype, oid)? {
                return Ok(name);
            }
        }
        Ok(ty.display_name())
    };
    let detail = format!(
        "Key columns \"{}\" of the referencing table and \"{}\" of the referenced table are of incompatible types: {} and {}.",
        local.name, parent.name, type_name(&local.ty)?, type_name(&parent.ty)?,
    );
    Err(incompatible_columns(key, "42804", detail))
}

pub(crate) fn incompatible_columns(key: &ForeignKey, sqlstate: &str, detail: String) -> SQLError {
    let Some(name) = key.name.as_deref() else {
        return SQLError::Internal("foreign key has no assigned name".into());
    };
    SQLError::Diagnostic {
        sqlstate: sqlstate.into(),
        message: format!("foreign key constraint \"{name}\" cannot be implemented"),
        detail: Some(detail),
        hint: None,
    }
}

pub fn foreign_key_comparison_types(
    catalog: &dyn PartitionCatalog,
    table: &str,
    fk: &ForeignKey,
) -> Result<ForeignKeyComparison, SQLError> {
    if fk.local_columns.len() != fk.ref_columns.len() {
        return Err(SQLError::Internal(
            "FOREIGN KEY local and referenced column counts diverged after validation".into(),
        ));
    }
    let local_columns = catalog
        .try_describe_table(table)
        .map_err(|error| dml_storage_error("FOREIGN KEY local columns", error))?
        .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
    let referenced_columns = catalog
        .try_describe_table(&fk.ref_table)
        .map_err(|error| dml_storage_error("FOREIGN KEY referenced columns", error))?
        .ok_or_else(|| SQLError::UnknownTable(fk.ref_table.clone()))?;
    let mut comparison_types = Vec::with_capacity(fk.local_columns.len());
    let mut local_types = Vec::with_capacity(fk.local_columns.len());
    let mut referenced_types = Vec::with_capacity(fk.ref_columns.len());
    let mut exact_reference_lookup = true;
    let mut exact_local_lookup = true;
    let mut equality_collations = KeyCollations::default();
    for (position, (local_column, referenced_column)) in
        fk.local_columns.iter().zip(&fk.ref_columns).enumerate()
    {
        let local = local_columns
            .iter()
            .find(|definition| definition.name == *local_column)
            .ok_or_else(|| SQLError::UnknownColumn(format!("{table}.{local_column}")))?;
        let parent = referenced_columns
            .iter()
            .find(|definition| definition.name == *referenced_column)
            .ok_or_else(|| {
                SQLError::UnknownColumn(format!("{}.{referenced_column}", fk.ref_table))
            })?;
        let comparison_type = comparison_type(fk, local, parent, ForeignKeyUse::Stored, None)?;
        equality_collations.select(position, Some(&comparison_type), parent.collation_oid);
        exact_reference_lookup &= comparison_type == parent.ty;
        exact_local_lookup &= comparison_type == local.ty;
        comparison_types.push(comparison_type);
        local_types.push(local.ty.clone());
        referenced_types.push(parent.ty.clone());
    }
    Ok(ForeignKeyComparison {
        comparison_types,
        equality_collations,
        local_types,
        referenced_types,
        exact_reference_lookup,
        exact_local_lookup,
    })
}

pub fn foreign_key_parent_values(
    fk: &ForeignKey,
    document: &Document,
    comparison: &ForeignKeyComparison,
) -> Result<Vec<Value>, SQLError> {
    comparison.normalize_referenced(
        fk.ref_columns
            .iter()
            .map(|column| document.get(column).cloned().unwrap_or(Value::Null))
            .collect(),
    )
}

fn normalize_typed_values(
    values: Vec<Value>,
    source_types: &[ColumnType],
    comparison_types: &[ColumnType],
) -> Result<Vec<Value>, SQLError> {
    if values.len() != source_types.len() || values.len() != comparison_types.len() {
        return Err(SQLError::Internal(
            "FOREIGN KEY value and comparison-type counts diverged after validation".into(),
        ));
    }
    values
        .into_iter()
        .zip(source_types)
        .zip(comparison_types)
        .map(|((value, source), target)| {
            crate::assignment::conversion::convert_value_to_column_type_from(
                value,
                target,
                Some(source),
            )
        })
        .collect()
}

pub fn normalize_foreign_key_values(
    values: Vec<Value>,
    comparison_types: &[ColumnType],
) -> Result<Vec<Value>, SQLError> {
    if values.len() != comparison_types.len() {
        return Err(SQLError::Internal(
            "FOREIGN KEY value and comparison-type counts diverged after validation".into(),
        ));
    }
    values
        .into_iter()
        .zip(comparison_types)
        .map(|(value, ty)| crate::assignment::conversion::convert_value_to_column_type(value, ty))
        .collect()
}
