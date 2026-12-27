//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Validate SQL key ordering and uniqueness before publishing a B-tree index.
pub mod diskann;
use crate::mutation::constraints::{context::MutationRead, index_keys::IndexExpressionContext};
use crate::query::runtime::QueryMemorySettings;
use uqa_sql::schema::indexes::unique::{
    validate_unique_index_method, validate_unique_partition_columns,
};
use uqa_sql::{
    ast::{CreateIndex, TableHierarchy},
    SQLError,
};

pub trait IndexBuildCatalog {
    fn table_hierarchy(&self, table: &str) -> Result<TableHierarchy, SQLError>;
    fn scan_tables(&self, table: &str) -> Result<Vec<String>, SQLError>;
    /// The partitions below `table`, each after its parent with siblings in partition bound order.
    fn partition_tree(
        &self,
        table: &str,
    ) -> Result<Vec<uqa_sql::semantics::partition::PartitionTreeNode>, SQLError>;
}
pub struct IndexBuildContext<'a> {
    pub catalog: &'a dyn IndexBuildCatalog,
    pub reads: &'a dyn MutationRead,
    pub cancellation: uqa_core::CancellationToken,
    pub expressions: IndexExpressionContext<'a>,
    pub memory: &'a dyn QueryMemorySettings,
    pub description: &'a dyn unique_build::IndexKeyDescription,
}
pub fn validate_index_keys(
    context: &IndexBuildContext<'_>,
    statement: &CreateIndex,
    name: &str,
    key_types: &[uqa_sql::ast::ColumnType],
) -> Result<(), SQLError> {
    validate_index_declaration(context.catalog, statement)?;
    if !build_compares_keys(statement, key_types)? {
        return Ok(());
    }
    validate_index_rows(
        context.catalog,
        context.rows(),
        statement,
        name,
        key_types,
        None,
    )
}

/// Declaration errors precede name collisions; existing row validation belongs to a real build.
pub fn validate_index_declaration(
    catalog: &dyn IndexBuildCatalog,
    statement: &CreateIndex,
) -> Result<(), SQLError> {
    if statement.unique {
        validate_unique_index_method(statement)?;
        validate_unique_partition_columns(statement, &catalog.table_hierarchy(&statement.table)?)?;
    }
    Ok(())
}

/// Whether building the index compares its keys: a unique build looks for a repeated key, and any build fails on a key whose comparison fails.
fn build_compares_keys(
    statement: &CreateIndex,
    key_types: &[uqa_sql::ast::ColumnType],
) -> Result<bool, SQLError> {
    use uqa_sql::schema::indexes::options::IndexBuilder;
    if !statement.unique
        && !key_types
            .iter()
            .any(uqa_sql::expr::type_comparison_can_fail)
    {
        return Ok(false);
    }
    Ok(IndexBuilder::resolve(statement)? == IndexBuilder::BTree)
}

/// Check the rows of the index's table, and of every partition below it, as one build under the index's name.
fn validate_index_rows(
    catalog: &dyn IndexBuildCatalog,
    rows: unique_build::UniqueBuildContext<'_>,
    statement: &CreateIndex,
    name: &str,
    key_types: &[uqa_sql::ast::ColumnType],
    progress: Option<&dyn progress::IndexBuildProgress>,
) -> Result<(), SQLError> {
    let hierarchy = catalog.table_hierarchy(&statement.table)?;
    let tables = if hierarchy.partition_spec.is_some() {
        catalog.scan_tables(&statement.table)?
    } else {
        vec![statement.table.clone()]
    };
    unique_build::UniqueIndexBuild {
        table: &statement.table,
        name,
        keys: &statement.columns,
        key_types,
        order: &statement.column_order,
        predicate: statement.predicate.as_deref(),
        nulls_not_distinct: statement.nulls_not_distinct,
    }
    .check_rows(
        rows,
        tables.iter().map(String::as_str),
        statement.unique,
        progress,
        |_, _| Ok(()),
    )
}

impl IndexBuildContext<'_> {
    pub(crate) fn rows(&self) -> unique_build::UniqueBuildContext<'_> {
        unique_build::UniqueBuildContext {
            reads: self.reads,
            cancellation: &self.cancellation,
            expressions: self.expressions,
            memory: self.memory,
            description: self.description,
        }
    }
}

pub(crate) mod binding;
pub(crate) mod build_keys;
pub(crate) use build_keys::IndexBuildKeys;
pub mod concurrent;
pub mod constraint_names;
pub mod creation;
#[cfg(test)]
mod declaration_tests;
pub mod relocation;
pub mod renaming;
pub(crate) mod type_changes;

pub mod progress;
pub mod references;
pub mod registration;
pub mod registry;
pub mod removal;
pub mod restoration;
pub mod routines;
pub mod unique_build;
