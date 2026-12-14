//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Built-in type binding for tests that construct catalog entries from SQL.

use crate::SQLError;

/// Resolve parser output before it becomes a catalog fixture. A stored column must have a concrete type even when its declaration used an unqualified identifier.
pub fn builtin_table(sql: &str) -> Result<crate::ast::CreateTable, SQLError> {
    let crate::Statement::CreateTable(mut table) = crate::compile(sql)?.remove(0) else {
        panic!("expected a table declaration: {sql}");
    };
    bind_columns(&mut table.columns)?;
    Ok(table)
}

pub(crate) fn bind_columns(columns: &mut [crate::ast::ColumnDef]) -> Result<(), SQLError> {
    for column in columns {
        column.ty = crate::type_resolution::resolve_declared_column_type(&NoRoutines, &column.ty)?;
    }
    Ok(())
}

pub(crate) struct NoRoutines;
impl crate::FunctionTypeResolver for NoRoutines {
    fn resolve_function_type(
        &self,
        _name: &str,
        _binding: Option<&crate::ast::FunctionBinding>,
        _argument_names: &[Option<String>],
        _argument_types: &[Option<crate::ColumnType>],
        _explicit_variadic: bool,
    ) -> Result<Option<crate::ColumnType>, crate::SQLError> {
        Ok(None)
    }
}
