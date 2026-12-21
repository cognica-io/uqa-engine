//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Check one table's rows as building a unique index over them does.

use super::build_keys::IndexBuildKeys;
use crate::mutation::constraints::{
    context::{ConstraintContext, MutationRead},
    index_keys::IndexExpressionContext,
};
use crate::query::runtime::QueryMemorySettings;
use uqa_core::Value;
use uqa_sql::{
    ast::{Expr, IndexKey},
    ColumnType, SQLError,
};

/// Describes the key values of an index for an error's detail, as `PostgreSQL`'s `BuildIndexValueDescription` does: `(names)=(values)`, or `None` when the current role may not see the key.
pub trait IndexKeyDescription {
    fn describe_index_key(
        &self,
        table: &str,
        keys: &[IndexKey],
        key_types: &[ColumnType],
        values: &[Value],
    ) -> Result<Option<String>, SQLError>;
}

/// The rows, expressions and sort memory that a unique index build reads.
#[derive(Clone, Copy)]
pub struct UniqueBuildContext<'a> {
    pub reads: &'a dyn MutationRead,
    pub cancellation: &'a uqa_core::CancellationToken,
    pub expressions: IndexExpressionContext<'a>,
    pub memory: &'a dyn QueryMemorySettings,
    pub description: &'a dyn IndexKeyDescription,
}

impl<'a> UniqueBuildContext<'a> {
    pub fn of(constraints: &'a ConstraintContext<'a>) -> Self {
        Self {
            reads: constraints.reads,
            cancellation: constraints.cancellation,
            expressions: constraints.index_expressions(),
            memory: constraints.memory,
            description: constraints,
        }
    }
}

/// A unique index over the rows of one table.
pub struct UniqueIndexBuild<'a> {
    /// The table whose rows the index holds; a partitioned table's index is built on each leaf.
    pub table: &'a str,
    /// The index's name, which a repeated key reports.
    pub name: &'a str,
    pub keys: &'a [IndexKey],
    /// The output type of each key, which prints a repeated key.
    pub key_types: &'a [ColumnType],
    pub order: &'a [uqa_sql::ast::IndexColumnOrder],
    pub predicate: Option<&'a Expr>,
    pub nulls_not_distinct: bool,
}

/// `could not create unique index "x"` with the repeated key, or `Duplicate keys exist.` when the key may not be shown.
pub fn duplicated_index_key(table: &str, name: &str, key: Option<String>) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "23505".into(),
        message: format!("could not create unique index \"{name}\""),
        detail: Some(key.map_or_else(
            || "Duplicate keys exist.".into(),
            |key| format!("Key {key} is duplicated."),
        )),
        hint: None,
    }
    .on_table_constraint(table, name)
}

/// Read the index's keys from the rows of its table and fail on a repeated key as `PostgreSQL`'s btree build does.
pub fn validate_unique_index_build(
    context: UniqueBuildContext<'_>,
    build: &UniqueIndexBuild<'_>,
) -> Result<(), SQLError> {
    build.check_rows(context, [build.table], true, None, |_, _| Ok(()))
}

impl UniqueIndexBuild<'_> {
    /// Evaluate the predicate and keys once per row, letting a physical build retain those same values before the SQL comparison sort.
    pub(crate) fn check_rows<'a>(
        &self,
        context: UniqueBuildContext<'_>,
        tables: impl IntoIterator<Item = &'a str>,
        unique: bool,
        progress: Option<&dyn super::progress::IndexBuildProgress>,
        mut capture: impl FnMut(uqa_core::DocId, Option<&[Value]>) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let mut keys = IndexBuildKeys::for_index(
            context.expressions,
            self.name,
            self.table,
            self.keys.iter().map(IndexKey::column),
            self.key_types,
            self.order,
            &uqa_storage::read_control::StorageReadControl::new(
                &uqa_core::memory::MemoryBudget::new(context.memory.work_mem_bytes()?),
                context.cancellation,
            ),
        )?;
        for table in tables {
            keys.read_table(context, table, self, progress, &mut capture)?;
        }
        keys.finish_scan(progress);
        if let Some(values) =
            keys.first_duplicate(unique, self.nulls_not_distinct, context.expressions.values)?
        {
            return Err(duplicated_index_key(
                self.table,
                self.name,
                context.description.describe_index_key(
                    self.table,
                    self.keys,
                    self.key_types,
                    &values,
                )?,
            ));
        }
        Ok(())
    }
}
