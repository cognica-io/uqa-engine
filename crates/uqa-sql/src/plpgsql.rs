//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PL/pgSQL` function bodies: typed AST, parser, and the variable
//! binding rewriter.
//!
//! Bodies are parsed with `libpg_query`'s `PL/pgSQL` parser
//! (`pg_query::parse_plpgsql`), which returns the same JSON dump
//! `PostgreSQL` itself produces. This module lowers that JSON into a
//! typed AST whose embedded SQL fragments are pre-compiled into
//! [`Expr`] / [`Statement`] values, ready for execution against the
//! engine.
//!
//! Variable references inside embedded SQL are plain column
//! references after compilation. At execution time the interpreter
//! rewrites them into literals through [`VariableResolver`] /
//! [`bind_statement_variables`] / [`bind_expression_variables`] before
//! handing the statement to the engine, after the binder has checked
//! each reference against the columns and relations the statement can
//! see, so that a name that is both a variable and a column resolves
//! as `plpgsql.variable_conflict` directs.

use serde_json::Value as JSONValue;
use uqa_core::Value;

use crate::ast::{
    CreateFunction, CursorDirection, Expr, FromClause, FunctionBody, FunctionParamMode,
    FunctionReturns, MergeWhen, Projection, RoutineColumnTypeReference, SelectStmt, Statement, CTE,
};
use crate::error::{Result, SQLError};

// ---------------------------------------------------------------------
// Typed AST
// ---------------------------------------------------------------------

/// A parsed `PL/pgSQL` function body: the flat datum table plus the
/// outermost block.
#[derive(Debug, Clone)]
pub struct PLpgSQLFunction {
    pub compilation: PLpgSQLCompilationIdentity,
    /// Scalar result identity from the compiled signature, including the implicit void result of an anonymous block.
    pub scalar_result_oid: Option<i64>,
    /// The call supplies the default collation of parameters and local variables.
    pub input_collation: Option<u32>,
    pub datums: Vec<PLpgSQLDatum>,
    pub action: PLpgSQLBlock,
    /// Datum holding the implicit `NEW` record for a trigger function.
    pub new_datum: Option<usize>,
    /// Datum holding the implicit `OLD` record for a trigger function.
    pub old_datum: Option<usize>,
    /// Index of the implicit `FOUND` variable in [`Self::datums`].
    pub found_datum: usize,
    /// The options the body declares before its first block.
    pub options: CompileOptions,
    /// How a name that is both a variable and a column resolves in this compilation of the body: the body's own option, or the setting of the session that compiled it.
    pub variable_conflict: VariableConflict,
}

impl PLpgSQLFunction {
    /// Datum indices synthesized for loop-local variables. The interpreter
    /// binds these names only while their loop runs so an outer variable with
    /// the same name stays visible elsewhere.
    pub fn loop_local_variable_datums(&self) -> std::collections::BTreeSet<usize> {
        let mut out = std::collections::BTreeSet::new();
        collect_loop_local_vars_block(&self.action, &mut out);
        out
    }

    /// Datum indices used as bound-cursor arguments. They are visible only
    /// while the cursor query is bound, not throughout the routine body.
    pub fn cursor_argument_datums(&self) -> std::collections::BTreeSet<usize> {
        let mut out = std::collections::BTreeSet::new();
        for datum in &self.datums {
            let PLpgSQLDatum::Var(var) = datum else {
                continue;
            };
            let Some(argument_row) = var.cursor.as_ref().and_then(|cursor| cursor.argument_row)
            else {
                continue;
            };
            if let Some(PLpgSQLDatum::Row { fields }) = self.datums.get(argument_row) {
                out.extend(fields.iter().map(|field| field.varno));
            }
        }
        out
    }
}

fn collect_loop_local_vars_block(
    block: &PLpgSQLBlock,
    out: &mut std::collections::BTreeSet<usize>,
) {
    collect_loop_local_vars_stmts(&block.body, out);
    for arm in block.exception_arms() {
        collect_loop_local_vars_stmts(&arm.body, out);
    }
}

fn collect_loop_local_vars_stmts(
    stmts: &[PLpgSQLStmt],
    out: &mut std::collections::BTreeSet<usize>,
) {
    for stmt in stmts {
        match stmt.unlocated() {
            PLpgSQLStmt::Block(block) => collect_loop_local_vars_block(block, out),
            PLpgSQLStmt::If {
                then_body,
                elsifs,
                else_body,
                ..
            } => {
                collect_loop_local_vars_stmts(then_body, out);
                for (_, body) in elsifs {
                    collect_loop_local_vars_stmts(body, out);
                }
                if let Some(body) = else_body {
                    collect_loop_local_vars_stmts(body, out);
                }
            }
            PLpgSQLStmt::Case {
                arms, else_body, ..
            } => {
                for (_, body) in arms {
                    collect_loop_local_vars_stmts(body, out);
                }
                if let Some(body) = else_body {
                    collect_loop_local_vars_stmts(body, out);
                }
            }
            PLpgSQLStmt::Loop { body, .. } | PLpgSQLStmt::While { body, .. } => {
                collect_loop_local_vars_stmts(body, out);
            }
            PLpgSQLStmt::ForI { var, body, .. } => {
                out.insert(*var);
                collect_loop_local_vars_stmts(body, out);
            }
            PLpgSQLStmt::ForCursor { target, body, .. } => {
                out.insert(*target);
                collect_loop_local_vars_stmts(body, out);
            }
            PLpgSQLStmt::ForQuery { body, .. }
            | PLpgSQLStmt::ForDynamic { body, .. }
            | PLpgSQLStmt::ForeachArray { body, .. } => {
                collect_loop_local_vars_stmts(body, out);
            }
            _ => {}
        }
    }
}

/// One entry in the function's flat datum table. `varno` / `dno`
/// references inside statements index into this table.
#[derive(Debug, Clone)]
pub enum PLpgSQLDatum {
    Var(Box<PLpgSQLVar>),
    /// `RECORD` variable (also `FOR rec IN ...` loop targets).
    Rec {
        name: String,
        /// The compiled declaration type. A generic RECORD obtains its layout on assignment.
        declared_type_oid: Option<u32>,
    },
    /// `rec.field` assignment target.
    RecField {
        field: String,
        parent: usize,
    },
    /// Multi-variable target list (`SELECT ... INTO a, b`).
    Row {
        fields: Vec<PLpgSQLRowField>,
    },
}

impl PLpgSQLDatum {
    /// Select the value's implicit collation after the runtime type is known.
    pub fn collation_oid(&self, ty: Option<&crate::ColumnType>, input: Option<u32>) -> Option<u32> {
        let Self::Var(variable) = self else {
            return None;
        };
        if !ty.is_some_and(crate::schema::composites::type_is_collatable) {
            return None;
        }
        match variable.collation {
            VariableCollation::Bound(oid) => Some(oid),
            VariableCollation::Inherit => input,
            VariableCollation::Declared(_) => None,
        }
    }

    pub fn name(&self) -> Option<&str> {
        match self {
            PLpgSQLDatum::Var(v) => Some(&v.name),
            PLpgSQLDatum::Rec { name, .. } => Some(name),
            PLpgSQLDatum::RecField { .. } | PLpgSQLDatum::Row { .. } => None,
        }
    }
}

/// Scalar `PL/pgSQL` variable (declared variable, parameter, loop
/// counter, or an internal compiler temporary).
#[derive(Debug, Clone)]
pub struct PLpgSQLVar {
    pub name: String,
    pub promise: Option<PLpgSQLPromise>,
    /// Resolved identity from a catalog-aware parse; absent in catalog-free JSON.
    pub type_oid: Option<u32>,
    /// Normalized type name (`integer`, `text`, ...). The engine resolves
    /// catalog-backed references such as `%TYPE` before execution.
    pub type_name: String,
    /// Exact relation-column identity emitted by the PL/pgSQL parser for a table-backed `%TYPE` declaration.
    pub type_reference: Option<RoutineColumnTypeReference>,
    /// An explicit declaration overrides the input collation of the call.
    pub collation: VariableCollation,
    pub default: Option<PLpgSQLExpression>,
    pub constant: bool,
    pub not_null: bool,
    /// Definition of a bound cursor declared with `CURSOR (...) FOR query`.
    pub cursor: Option<PLpgSQLCursor>,
    /// Source line of the declaration; used to disambiguate loop
    /// variables that shadow outer names.
    pub lineno: Option<i64>,
}

/// The parser retains a name only until the routine catalog binds the declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VariableCollation {
    Inherit,
    Declared(String),
    Bound(u32),
}

/// The compiler operation that supplies an implicit trigger variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
pub enum PLpgSQLPromise {
    #[serde(rename = "TG_NAME")]
    TriggerName,
    #[serde(rename = "TG_WHEN")]
    Timing,
    #[serde(rename = "TG_LEVEL")]
    Level,
    #[serde(rename = "TG_OP")]
    Operation,
    #[serde(rename = "TG_RELID")]
    RelationOID,
    #[serde(rename = "TG_TABLE_NAME")]
    TableName,
    #[serde(rename = "TG_TABLE_SCHEMA")]
    TableSchema,
    #[serde(rename = "TG_NARGS")]
    ArgumentCount,
    #[serde(rename = "TG_ARGV")]
    Arguments,
    #[serde(rename = "TG_EVENT")]
    Event,
    #[serde(rename = "TG_TAG")]
    CommandTag,
}

#[derive(Debug, Clone)]
pub struct PLpgSQLCursor {
    pub query: PLpgSQLStatement,
    pub source_sql: std::sync::Arc<str>,
    pub argument_row: Option<usize>,
    /// Explicit declaration scroll mode. `None` leaves scrollability query-dependent.
    pub scroll: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct PLpgSQLCursorArgument {
    pub name: Option<String>,
    pub expr: Expr,
}

/// Query source selected by one `OPEN` statement.
#[derive(Debug, Clone)]
pub enum PLpgSQLCursorOpen {
    Bound {
        arguments: PLpgSQLCursorArguments,
    },
    Static {
        query: Box<PLpgSQLStatement>,
        source_sql: std::sync::Arc<str>,
        scroll: Option<bool>,
    },
    Dynamic {
        query: PLpgSQLExpression,
        params: Vec<PLpgSQLExpression>,
        scroll: Option<bool>,
    },
}

/// Constant or run-time expression controlling cursor movement.
#[derive(Debug, Clone)]
pub enum PLpgSQLCursorCount {
    Constant(i64),
    Expression(PLpgSQLExpression),
}

/// `name -> datum` slot of a row target.
#[derive(Debug, Clone)]
pub struct PLpgSQLRowField {
    pub name: String,
    pub varno: usize,
}

/// `[DECLARE ...] BEGIN ... [EXCEPTION ...] END` block.
#[derive(Debug, Clone)]
pub struct PLpgSQLBlock {
    pub initvarnos: Vec<usize>,
    pub label: Option<String>,
    pub body: Vec<PLpgSQLStmt>,
    pub exceptions: Option<PLpgSQLExceptionBlock>,
}

impl PLpgSQLBlock {
    pub fn exception_arms(&self) -> &[PLpgSQLExceptionArm] {
        self.exceptions
            .as_ref()
            .map_or(&[], |handler| &handler.arms)
    }
}

#[derive(Debug, Clone)]
pub struct PLpgSQLExceptionBlock {
    pub sqlstate_datum: usize,
    pub sqlerrm_datum: usize,
    pub arms: Vec<PLpgSQLExceptionArm>,
}

/// One `WHEN cond [OR cond ...] THEN stmts` arm of an exception
/// section.
#[derive(Debug, Clone)]
pub struct PLpgSQLExceptionArm {
    /// Lower-cased condition names (`others`, `division_by_zero`,
    /// ...). Explicit `SQLSTATE 'xxxxx'` conditions arrive as the
    /// five-character code.
    pub conditions: Vec<String>,
    pub body: Vec<PLpgSQLStmt>,
}

/// `RAISE` severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RaiseLevel {
    Debug,
    Log,
    Info,
    Notice,
    Warning,
    Error,
}

impl RaiseLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            RaiseLevel::Debug => "DEBUG",
            RaiseLevel::Log => "LOG",
            RaiseLevel::Info => "INFO",
            RaiseLevel::Notice => "NOTICE",
            RaiseLevel::Warning => "WARNING",
            RaiseLevel::Error => "ERROR",
        }
    }

    /// The level of the notice a `RAISE` at this level reports, or `None` for `EXCEPTION`, which raises an error.
    pub const fn notice_level(self) -> Option<crate::NoticeLevel> {
        match self {
            RaiseLevel::Debug => Some(crate::NoticeLevel::Debug),
            RaiseLevel::Log => Some(crate::NoticeLevel::Log),
            RaiseLevel::Info => Some(crate::NoticeLevel::Info),
            RaiseLevel::Notice => Some(crate::NoticeLevel::Notice),
            RaiseLevel::Warning => Some(crate::NoticeLevel::Warning),
            RaiseLevel::Error => None,
        }
    }
}

/// Assignment / `INTO` target.
#[derive(Debug, Clone)]
pub enum IntoTarget {
    /// A `RECORD` variable receives the whole row.
    Rec(usize),
    /// Positional list of scalar targets.
    Row(Vec<PLpgSQLRowField>),
}

/// Executable `PL/pgSQL` statement.
#[derive(Debug, Clone)]
pub enum PLpgSQLStmt {
    /// Original parser statement position, retained independently of its executable fragments.
    Located {
        line: i64,
        statement: Box<Self>,
    },
    Block(PLpgSQLBlock),
    /// `target := expr` (also `=`). `target` indexes the datum table.
    Assign {
        target: usize,
        expr: PLpgSQLExpression,
    },
    If {
        cond: PLpgSQLExpression,
        then_body: Vec<PLpgSQLStmt>,
        elsifs: Vec<(PLpgSQLExpression, Vec<PLpgSQLStmt>)>,
        else_body: Option<Vec<PLpgSQLStmt>>,
    },
    /// CASE statement. Simple form carries `t_expr` + the temporary
    /// datum the compiler references from each rewritten WHEN.
    Case {
        t_expr: Option<PLpgSQLExpression>,
        t_varno: Option<usize>,
        arms: Vec<(PLpgSQLExpression, Vec<PLpgSQLStmt>)>,
        else_body: Option<Vec<PLpgSQLStmt>>,
    },
    Loop {
        label: Option<String>,
        body: Vec<PLpgSQLStmt>,
    },
    While {
        label: Option<String>,
        cond: PLpgSQLExpression,
        body: Vec<PLpgSQLStmt>,
    },
    /// `FOR i IN [REVERSE] lower..upper [BY step] LOOP`.
    ForI {
        label: Option<String>,
        var: usize,
        lower: PLpgSQLExpression,
        upper: PLpgSQLExpression,
        step: Option<PLpgSQLExpression>,
        reverse: bool,
        body: Vec<PLpgSQLStmt>,
    },
    /// `FOR target IN <query> LOOP`.
    ForQuery {
        label: Option<String>,
        target: IntoTarget,
        query: PLpgSQLStatement,
        source_sql: std::sync::Arc<str>,
        body: Vec<PLpgSQLStmt>,
    },
    /// `FOR target IN EXECUTE query [USING params] LOOP`.
    ForDynamic {
        label: Option<String>,
        target: IntoTarget,
        query: PLpgSQLExpression,
        params: Vec<PLpgSQLExpression>,
        body: Vec<PLpgSQLStmt>,
    },
    /// `FOR recordvar IN bound_cursor [(arguments)] LOOP`.
    ForCursor {
        label: Option<String>,
        target: usize,
        cursor: usize,
        arguments: PLpgSQLCursorArguments,
        body: Vec<PLpgSQLStmt>,
    },
    /// `FOREACH target [SLICE n] IN ARRAY expression LOOP`.
    ForeachArray {
        label: Option<String>,
        target: usize,
        slice: usize,
        expr: PLpgSQLExpression,
        body: Vec<PLpgSQLStmt>,
    },
    /// `EXIT` (`is_exit`) or `CONTINUE`, optionally labelled and
    /// conditional (`WHEN cond`).
    Exit {
        is_exit: bool,
        label: Option<String>,
        cond: Option<PLpgSQLExpression>,
    },
    Return {
        value: Option<PLpgSQLReturnValue>,
    },
    /// `RETURN NEXT [expr]` - bare form emits the current OUT /
    /// TABLE column values.
    ReturnNext {
        value: Option<PLpgSQLReturnValue>,
    },
    ReturnQuery {
        query: PLpgSQLStatement,
    },
    ReturnQueryExecute {
        query: PLpgSQLExpression,
        params: Vec<PLpgSQLExpression>,
    },
    Raise {
        level: RaiseLevel,
        condition: Option<String>,
        message: Option<String>,
        params: Vec<PLpgSQLExpression>,
        options: Vec<RaiseOption>,
    },
    /// `ASSERT condition [, message]`.
    Assert {
        condition: PLpgSQLExpression,
        message: Option<PLpgSQLExpression>,
    },
    /// Embedded SQL statement, optionally `INTO [STRICT] target`.
    ExecSQL {
        stmt: PLpgSQLStatement,
        into: Option<IntoTarget>,
        strict: bool,
    },
    /// `EXECUTE <string> [INTO [STRICT] target] [USING params]`.
    DynExecute {
        query: PLpgSQLExpression,
        params: Vec<PLpgSQLExpression>,
        into: Option<IntoTarget>,
        strict: bool,
    },
    Perform {
        query: PLpgSQLStatement,
    },
    OpenCursor {
        cursor: usize,
        open: PLpgSQLCursorOpen,
    },
    FetchCursor {
        cursor: usize,
        target: IntoTarget,
        direction: CursorDirection,
        count: PLpgSQLCursorCount,
    },
    MoveCursor {
        cursor: usize,
        direction: CursorDirection,
        count: PLpgSQLCursorCount,
    },
    CloseCursor {
        cursor: usize,
    },
    /// Procedural `COMMIT [AND [NO] CHAIN]`.
    Commit {
        chain: bool,
    },
    /// Procedural `ROLLBACK [AND [NO] CHAIN]`.
    Rollback {
        chain: bool,
    },
    /// `GET DIAGNOSTICS var = KIND [, ...]` as `(kind, target datum)`.
    GetDiagnostics {
        stacked: bool,
        items: Vec<(DiagnosticItem, usize)>,
    },
}

/// Value source for `RETURN` and `RETURN NEXT`. `PostgreSQL` 18 stores a simple
/// datum reference in `retvarno`, distinct from a general SQL expression.
#[derive(Debug, Clone)]
pub enum PLpgSQLReturnValue {
    Expr(PLpgSQLExpression),
    Datum(usize),
}

// ---------------------------------------------------------------------
// Parsing: definition -> canonical text -> libpg_query JSON -> AST
// ---------------------------------------------------------------------

/// Parse the `PL/pgSQL` body of a stored definition. The definition
/// is re-serialized into a canonical `CREATE FUNCTION` statement so
/// restore-from-catalog and fresh DDL take the same path.
mod binding;
mod conditions;
mod diagnostics;
mod json_validation;
mod lowering_expression;
mod lowering_statement;
mod options;
mod parsing;
mod variable_conflicts;

use json_validation::{
    ensure_single_tag, expect_tag, json_bool_or_false, json_i64_or_zero, json_kind,
    json_optional_i64, json_optional_str, json_optional_usize, json_usize_or_zero,
    normalize_plpgsql_type, optional_array, require, require_i64, require_nonempty_str,
    validate_assignable_datum, validate_record_datum, validate_scalar_datum,
};
use lowering_expression::{lower_expr, lower_expr_list, lower_full_statement};
use lowering_statement::{lower_block, lower_cursor_scroll_options};
use parsing::{lower_row_fields, normalize_condition};

pub use binding::{
    bind_expr, bind_select, bind_statement, ResolvedVariable, RewriteReference, VariableResolver,
};
pub use conditions::{condition_sqlstate, condition_sqlstates};
pub use lowering_expression::{compile_embedded_statements, compile_expression_text};
pub use options::{compile_options, CompileOptions, VariableConflict};
pub use parameters::parameter_type_mismatch_with_control;
pub use parsing::{
    parse_do_block, parse_do_block_with_catalog, parse_function, parse_function_with_catalog,
    parse_function_with_catalog_mode,
};
pub use pg_query::{PlpgsqlCatalog, PlpgsqlType};
pub use variable_conflicts::{
    bind_expression_variables, bind_statement_variables, VariableSiteResolver,
};

#[cfg(test)]
mod tests;

pub mod runtime_diagnostics;

mod fragments;
pub use fragments::{
    is_simple_expression_plan, is_simple_expression_plan_with_control, PLpgSQLCompilationIdentity,
    PLpgSQLCompileMode, PLpgSQLCursorArguments, PLpgSQLExpression, PLpgSQLFragment,
    PLpgSQLParseMode, PLpgSQLSource, PLpgSQLStatement,
};

mod parameters;
pub use parameters::{
    parameter_type_mismatch, parameterize_statement_variables,
    parameterize_statement_variables_owned, OwnedPLpgSQLVariableBindings,
    OwnedVariableSiteResolver, PLpgSQLInput, PLpgSQLVariableBindings, PLpgSQLVariableReference,
};

mod blocks;
mod raise;
pub use diagnostics::DiagnosticItem;
pub use raise::{RaiseDiagnostic, RaiseOption, RaiseOptionKind};
