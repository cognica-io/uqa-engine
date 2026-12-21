//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Table-function call metadata and positional result transport.

use crate::functions::{SQLTableFunctionResult, SQLTableFunctionStream};
use crate::ScalarExpr;
use uqa_core::memory::{AllocationUsage, Produced, ProductionControl};
use uqa_core::Value;
use uqa_sql::SQLError;

#[derive(Clone, Copy)]
pub struct TableFunctionCall<'a> {
    pub name: &'a str,
    pub binding: Option<&'a uqa_sql::ast::FunctionBinding>,
    pub output_name: &'a str,
    pub relations: Option<&'a uqa_sql::ast::OperatorJoinRelations>,
    pub args: &'a [ScalarExpr],
    /// State owned by the caller's already-bound argument expressions. A one-shot
    /// caller may leave this absent and let the table-function entry bind them.
    pub function_states: Option<&'a crate::scalar::FunctionCallStates>,
    /// Metadata owned by the prepared table call, independently of argument expressions.
    pub routine_descriptions:
        Option<&'a uqa_sql::routines::invocation::descriptions::RoutineCallDescriptions>,
    pub alias: Option<&'a str>,
    pub column_aliases: &'a [String],
    pub ordinality: bool,
    pub column_types: &'a [String],
}

/// SQL-visible column metadata paired with positional table-function rows. Column names never participate in row transport, so duplicate and unnamed outputs remain distinct physical attributes.
pub struct ScopedTableFunctionRows<'a, C> {
    pub columns: C,
    pub rows: crate::SQLRowStream<'a, crate::PhysicalRow>,
}

pub type TableFunctionRows<C = Vec<String>> = ScopedTableFunctionRows<'static, C>;

/// A scan may borrow the active session until the physical source closes.
pub type TableFunctionScan<'a> = ScopedTableFunctionRows<'a, Produced<Vec<String>>>;

/// Keeps the result descriptor charged to its request until schema binding releases it.
pub type RetainedTableFunctionRows = TableFunctionRows<Produced<Vec<String>>>;

#[derive(Clone, Copy)]
struct ResultColumns<'a> {
    aliases: &'a [String],
    ordinality: bool,
    control: ProductionControl<'a>,
}

impl ResultColumns<'_> {
    fn builtin(&self, name: &str) -> Result<Produced<Vec<String>>, SQLError> {
        uqa_sql::semantics::table_function_empty_schema_with_control(
            name,
            name,
            None,
            self.aliases,
            1,
            self.ordinality,
            &self.control,
        )
    }

    fn resolve(&self, defaults: &[impl AsRef<str>]) -> Result<Produced<Vec<String>>, SQLError> {
        uqa_sql::semantics::apply_table_function_aliases_with_control(
            defaults,
            self.aliases,
            self.ordinality,
            &self.control,
        )
    }

    /// The callback owns its original buffers. SQL owns the names it substitutes for them.
    fn returned(&self, names: Vec<String>) -> Result<Produced<Vec<String>>, SQLError> {
        let memory = if self.control.budget().is_some() {
            self.control
                .reserve(AllocationUsage::measure(&names, &self.control)?.allocated_bytes)?
        } else {
            None
        };
        let names = self.control.finish(names, memory)?;
        if self.aliases.is_empty() && !self.ordinality {
            return Ok(names);
        }
        self.resolve(&names)
    }
}

fn validate_registered_columns(
    name: &str,
    declared: Option<&[String]>,
    actual: &[String],
) -> Result<(), SQLError> {
    if declared.is_some_and(|declared| declared != actual) {
        return Err(SQLError::TypeMismatch(format!(
            "table function `{name}` returned columns different from its registered descriptor"
        )));
    }
    Ok(())
}

impl<C> TableFunctionRows<C> {
    pub fn new(columns: C, rows: crate::PhysicalProjectRows) -> Self {
        Self { columns, rows }
    }

    pub fn materialized(columns: C, rows: Vec<Vec<Value>>) -> Self {
        Self::new(
            columns,
            crate::SQLRowStream::new(
                rows.into_iter()
                    .map(|values| Ok(crate::PhysicalRow::from_values(values))),
            ),
        )
    }
}

impl TableFunctionRows {
    fn name_returned_columns(
        mut self,
        names: ResultColumns<'_>,
    ) -> Result<RetainedTableFunctionRows, SQLError> {
        let columns = names
            .returned(self.columns)
            .map_err(|error| self.rows.fail(error))?;
        Ok(TableFunctionRows::new(columns, self.rows))
    }

    pub(crate) fn retain_columns(
        self,
        control: &ProductionControl<'_>,
    ) -> Result<RetainedTableFunctionRows, SQLError> {
        self.name_returned_columns(ResultColumns {
            aliases: &[],
            ordinality: false,
            control: *control,
        })
    }
}

impl<'a> TableFunctionScan<'a> {
    /// Release the column descriptor after checking its width. Close a mismatched scan before returning its error.
    pub(crate) fn into_rows(
        mut self,
        width: usize,
        source: impl std::fmt::Display,
    ) -> Result<crate::SQLRowStream<'a, crate::PhysicalRow>, SQLError> {
        if self.columns.len() != width {
            let error = SQLError::Internal(format!(
                "{source} produced {} columns for a {width}-column source",
                self.columns.len(),
            ));
            return Err(self.rows.fail(error));
        }
        Ok(self.rows)
    }
}
impl RetainedTableFunctionRows {
    fn into_uncontrolled(self) -> TableFunctionRows {
        TableFunctionRows::new(
            self.columns
                .into_uncontrolled()
                .expect("ordinary table function columns"),
            self.rows,
        )
    }
}

pub fn registered_table_function_rows(
    name: &str,
    result: SQLTableFunctionResult,
    _alias: Option<&str>,
    column_aliases: &[String],
) -> Result<TableFunctionRows, SQLError> {
    returned_table_function_rows(name, result)?
        .name_returned_columns(ResultColumns {
            aliases: column_aliases,
            ordinality: false,
            control: ProductionControl::uncontrolled(),
        })
        .map(RetainedTableFunctionRows::into_uncontrolled)
}

fn returned_table_function_rows(
    name: &str,
    result: SQLTableFunctionResult,
) -> Result<TableFunctionRows, SQLError> {
    if result.columns.is_empty() {
        return Err(SQLError::TypeMismatch(format!(
            "table function `{name}` returned no columns"
        )));
    }
    for values in &result.rows {
        if values.len() != result.columns.len() {
            return Err(SQLError::TypeMismatch(format!(
                "table function `{name}` row has {} values for {} columns",
                values.len(),
                result.columns.len()
            )));
        }
    }
    Ok(TableFunctionRows::materialized(result.columns, result.rows))
}

pub fn registered_table_function_row_stream(
    name: &str,
    result: SQLTableFunctionStream,
    _alias: Option<&str>,
    column_aliases: &[String],
) -> Result<TableFunctionRows, SQLError> {
    returned_table_function_stream(name, result, &ProductionControl::uncontrolled())?
        .name_returned_columns(ResultColumns {
            aliases: column_aliases,
            ordinality: false,
            control: ProductionControl::uncontrolled(),
        })
        .map(RetainedTableFunctionRows::into_uncontrolled)
}

fn returned_table_function_stream(
    name: &str,
    mut result: SQLTableFunctionStream,
    control: &ProductionControl<'_>,
) -> Result<TableFunctionRows, SQLError> {
    if result.columns.is_empty() {
        let error = SQLError::TypeMismatch(format!("table function `{name}` returned no columns"));
        return Err(result.rows.fail(error));
    }
    let expected_width = result.columns.len();
    let function_name = control
        .copy_text(name)
        .map_err(|error| result.rows.fail(error.into()))?;
    Ok(TableFunctionRows::new(
        result.columns,
        result.rows.map_rows(move |values| {
            if values.len() != expected_width {
                return Err(SQLError::TypeMismatch(format!(
                    "table function `{}` row has {} values for {expected_width} columns",
                    function_name.as_str(),
                    values.len()
                )));
            }
            Ok(crate::PhysicalRow::from_values(values))
        }),
    ))
}

pub mod values;

pub mod rows_from;

mod acl;
mod analyzers;
pub use analyzers::analyze_text;
pub mod context;
mod deferred;
pub use deferred::DeferredTableFunctionRows;
mod dispatch;
mod graphs;
mod records;
mod regular_expressions;
mod stream;
mod unnest;
pub(crate) use stream::deferred_table_function_columns_with_control;
pub use stream::{
    build_table_function_row_stream_with_control, build_table_function_row_stream_with_row,
    build_table_scan, deferred_table_function_columns,
};
