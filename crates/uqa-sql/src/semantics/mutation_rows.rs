//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Declared and hidden column schemas shared by mutation analysis and row execution.
use crate::{ast::ColumnDef, RowSchema, SQLError};

/// Relation metadata observed by mutation row construction.
pub trait MutationRowCatalog: Sync {
    fn target_row_type(
        &self,
        table: &str,
    ) -> Result<Option<crate::ast::CompositeTypeReference>, SQLError>;
    fn column_definitions(&self, table: &str) -> Result<Option<Vec<ColumnDef>>, String>;
    fn column_names(&self, table: &str) -> Result<Vec<String>, String>;
    /// Visit declared names without resolving DEFAULT or generated expressions. Native catalogs lend an immutable declaration generation without copying its payloads.
    fn visit_column_names_with_control(
        &self,
        table: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
        read: &mut dyn FnMut(&str) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        control.check()?;
        let names = self.column_names(table).map_err(SQLError::Internal)?;
        for name in &names {
            control.check()?;
            read(name)?;
        }
        Ok(())
    }
    fn view_schema(&self, name: &str) -> Result<RowSchema, SQLError>;
}

pub fn null_target_schema(
    relations: &dyn MutationRowCatalog,
    table: &str,
    qualifier: &str,
) -> Result<RowSchema, SQLError> {
    let definitions = relations
        .column_definitions(table)
        .map_err(|error| dml_storage_error("DML row schema lookup", error))?
        .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
    let mut columns = if definitions.is_empty() {
        relations
            .column_names(table)
            .map_err(|error| dml_storage_error("DML row schema lookup", error))?
    } else {
        definitions
            .iter()
            .map(|definition| definition.name.clone())
            .collect::<Vec<_>>()
    };
    let mut types = columns
        .iter()
        .map(|column| {
            definitions
                .iter()
                .find(|definition| definition.name == *column)
                .map(|definition| definition.ty.clone())
        })
        .collect::<Vec<_>>();
    super::append_mutation_metadata(&mut columns, &mut types);
    Ok(
        RowSchema::with_qualified_types(qualifier, columns, types).with_mutation_range(
            qualifier,
            relations.target_row_type(table)?,
            false,
        ),
    )
}

fn dml_storage_error(action: &str, error: impl std::fmt::Display) -> SQLError {
    SQLError::Internal(format!("{action} failed in storage backend: {error}"))
}
