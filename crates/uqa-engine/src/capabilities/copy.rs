//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind COPY relation metadata, privileges, and nested statements to the active session.
use crate::{Engine, TableState};
use std::sync::Arc;
use uqa_execution::copy::{
    CopyExecutionContext, CopyPrivileges, CopyProgress, CopyRows, CopyStatements,
};
use uqa_sql::catalog::resolution::RelationKind;
use uqa_sql::{
    assignment::columns::ColumnCatalogError,
    ast::{ColumnDef, InsertStmt},
    catalog::security::table::TableACLPrivilege,
    copy::stream::{CopyCatalog, CopyRelation},
    SQLError, SQLParam,
};
impl Engine {
    pub(crate) fn copy_execution_context(&self) -> CopyExecutionContext<'_> {
        CopyExecutionContext {
            catalog: self,
            privileges: self,
            statements: self,
            output: self,
            memory: self.session.as_ref(),
            cancellation: &self.runtime.cancellation,
        }
    }
}
struct CopyTable(Arc<TableState>);
impl CopyRelation for CopyTable {
    fn relation_oid(&self) -> Option<u32> {
        Some(self.0.relation_oids().relation)
    }
    fn columns(&self) -> Vec<ColumnDef> {
        self.0.columns.read().clone()
    }
    fn is_partitioned(&self) -> bool {
        self.0.hierarchy.read().partition_spec.is_some()
    }
}
impl CopyCatalog for Engine {
    fn resolve_relation_kind(
        &self,
        name: &str,
    ) -> Result<Option<(String, RelationKind)>, SQLError> {
        self.try_resolve_visible_relation_kind(name)
    }
    fn table(&self, name: &str) -> Result<Option<Box<dyn CopyRelation + '_>>, ColumnCatalogError> {
        self.try_table(name)
            .map(|table| table.map(|table| Box::new(CopyTable(table)) as Box<dyn CopyRelation>))
            .map_err(|error| Box::new(error) as _)
    }
}
impl CopyPrivileges for Engine {
    fn ensure_any_column(&self, table: &str, privilege: TableACLPrivilege) -> Result<(), SQLError> {
        self.ensure_any_column_privilege(table, privilege)
    }
    fn ensure_column(
        &self,
        table: &str,
        column: &str,
        privilege: TableACLPrivilege,
    ) -> Result<(), SQLError> {
        self.ensure_column_privilege(table, column, privilege)
    }
}
impl CopyStatements for Engine {
    fn bind_condition(
        &self,
        table: &str,
        qualifier: &str,
        condition: &uqa_sql::copy::CopyFilter,
    ) -> Result<uqa_sql::copy::stream::CopyCondition, SQLError> {
        let scope = super::query_scope::new_for_catalog_binding(self)?;
        let binding = uqa_execution::query::binding::binding_context(&scope)?;
        uqa_sql::copy::stream::bind_condition(
            &uqa_sql::schema::SchemaBindingContext {
                catalog: self,
                binding: &binding,
            },
            table,
            qualifier,
            condition,
        )
    }
    fn begin_copy(
        &self,
        direction: uqa_sql::copy::CopyDirection,
        relation: Option<u32>,
    ) -> Option<Box<dyn CopyProgress + '_>> {
        self.session.begin_copy_progress(direction, relation)
    }
    fn insert_from(&self, target: InsertStmt, rows: &mut CopyRows<'_>) -> Result<u64, SQLError> {
        uqa_execution::statement::compiled::execute_copy_insert(
            &self.compiled_statement_context(),
            target,
            rows,
        )
    }
    fn execute_text_with_output(
        &self,
        text: &str,
        params: &[SQLParam],
        consume: &mut dyn FnMut(
            uqa_execution::statement::plan_executor::StatementOutput,
        ) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        uqa_execution::statement::batch::execute_with_output(
            &self.batch_execution_context(),
            text,
            params,
            consume,
        )
    }
}
