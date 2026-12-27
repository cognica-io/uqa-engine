//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! PL/pgSQL activation records, control flow, cursor loops, and diagnostics.

use diagnostics::{
    arm_matches, looks_like_sqlstate, result_row_count, result_row_values,
    return_query_context_error, routine_message, strict_into_check, to_i64_value,
};
use std::collections::{BTreeSet, HashMap};
use transaction::DirectRoutineCommandGuard;
use uqa_core::{ArrayValue, Value};
use uqa_sql::assignment::routines::{coerce_routine_value, coerce_routine_value_from};
use uqa_sql::ast::{
    ColumnType, CreateFunction, CursorDirection, Expr, FetchCursorStmt, FunctionReturns, Statement,
};
use uqa_sql::expr::{cast_value_from, coercion_type_name, value_type_name};
use uqa_sql::plpgsql::runtime_diagnostics as diagnostics;
use uqa_sql::plpgsql::{
    condition_sqlstate, IntoTarget, PLpgSQLBlock, PLpgSQLCursorCount, PLpgSQLCursorOpen,
    PLpgSQLDatum, PLpgSQLExpression, PLpgSQLFunction, PLpgSQLReturnValue, PLpgSQLRowField,
    PLpgSQLStatement, PLpgSQLStmt, RaiseLevel, ResolvedVariable, VariableConflict,
    VariableResolver,
};
use uqa_sql::type_resolution::canonical_routine_type_name;
use uqa_sql::{compile, SQLError, SQLParam, SQLResult};
pub mod catalog;
pub mod compilation;
pub mod configuration;
pub mod context;
pub mod definition;
pub mod privileges;
pub mod registration;
pub mod removal;
pub mod rename;
pub mod restoration;
pub mod rewrites;
pub(crate) mod targets;
pub mod transaction;
pub use context::RoutineContext;
mod blocks;
mod control_flow;
mod cursors;
mod datum;
mod descriptions;
mod error_context;
pub(crate) use error_context::with_action_statement;
mod plans;
pub mod preparation;
mod records;
mod resolver;
mod sql_runtime;
mod state;
mod statements;
mod transaction_control;
pub use records::shape_trigger_outcome;
mod trigger_tuple;
pub use trigger_tuple::TriggerResult;
pub(crate) use trigger_tuple::{TriggerInput, TriggerTuple};

pub struct TriggerRoutineContext {
    pub row_descriptor: std::sync::Arc<uqa_sql::expr::composites::CompositeTypeDescriptor>,
    pub old: Value,
    pub new: Value,
    pub name: String,
    pub when: String,
    pub row: bool,
    pub operation: String,
    pub table_name: String,
    pub table_schema: String,
    pub arguments: Vec<String>,
}
/// Control-flow signal propagated by statement execution.
enum Flow {
    Normal,
    Exit(Option<String>),
    Continue(Option<String>),
    Return,
}

/// Flow classification of one loop iteration.
enum LoopSignal {
    Continue,
    Break,
    Propagate(Flow),
}

/// Result of one routine execution before caller-context shaping.
pub struct RoutineOutcome {
    pub value: Value,
    pub out_values: Vec<Value>,
    pub set_rows: Vec<Vec<Value>>,
    pub anonymous_record_column_types: Option<Vec<Option<ColumnType>>>,
    /// SQL's final statement layout controls whole-row checks versus per-column assignment. Procedural routines have no SQL result layout.
    pub sql_result_kind: Option<uqa_sql::routines::result_check::SQLFunctionResultKind>,
}

impl RoutineOutcome {
    fn scalar(value: Value) -> Self {
        Self {
            value,
            out_values: Vec::new(),
            set_rows: Vec::new(),
            anonymous_record_column_types: None,
            sql_result_kind: None,
        }
    }
}

/// Mutable activation record for one PL/pgSQL invocation.
pub struct Interpreter<'a> {
    preparations: std::sync::Arc<preparation::PLpgSQLPreparations>,
    descriptions: Option<descriptions::ProceduralDescriptions<'a>>,
    services: RoutineContext<'a>,
    planning: uqa_core::memory::OwnedProductionControl,
    def: &'a CreateFunction,
    datums: &'a [PLpgSQLDatum],
    input_collation: Option<u32>,
    values: Vec<Value>,
    /// A simple CASE operand takes its type from the evaluated expression for the duration of arm selection.
    case_operand: Option<(usize, Option<ColumnType>)>,
    record_descriptors: HashMap<usize, records::RecordVariableDescriptor>,
    bindings: HashMap<String, Vec<usize>>,
    cursor_arguments: BTreeSet<usize>,
    /// Original causes in active exception handlers for bare RAISE.
    err_stack: Vec<SQLError>,
    error_context_attached: bool,
    record_target: Option<RecordReturnTarget<'a>>,
    set_rows: Vec<Vec<Value>>,
    ret: Value,
    ret_record_types: Option<Vec<Option<ColumnType>>>,
    out_datums: Vec<usize>,
    found: usize,
    last_row_count: i64,
    is_set: bool,
    returns_void: bool,
    /// How a name that is both a variable and a column of an embedded statement resolves in this compilation of the body.
    variable_conflict: VariableConflict,
}

struct RecordReturnTarget<'a> {
    catalog: &'a dyn uqa_sql::routines::declaration::RoutineTypeCatalog,
    columns: Vec<uqa_sql::routines::result_check::SQLFunctionResultColumn>,
}

/// Maps variable names and positional parameters onto an activation record.
struct DatumResolver<'a> {
    descriptions: Option<descriptions::ProceduralDescriptions<'a>>,
    types: &'a dyn uqa_sql::assignment::routines::RoutineValueContext,
    datums: &'a [PLpgSQLDatum],
    input_collation: Option<u32>,
    values: &'a [Value],
    case_operand: Option<&'a (usize, Option<ColumnType>)>,
    record_descriptors: &'a HashMap<usize, records::RecordVariableDescriptor>,
    bindings: &'a HashMap<String, Vec<usize>>,
    param_count: usize,
}

pub mod arguments;
pub mod sql_body;

pub mod invocation;
