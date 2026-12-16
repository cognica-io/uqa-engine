//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scalar call dispatch after arguments have been normalized and evaluated.

use uqa_core::{ArrayValue, Value};

use crate::catalog::builtin_routines::SequenceFunction;
use crate::error::{Result, SQLError};

use super::context::EvalContext;
use super::conversion::to_f64;
use super::diagnostics::{unknown_function_error, value_type_name};
use super::json::{jsonpath_candidate, jsonpath_match};
use super::random;
use super::scalar_dispatch::{eval_scalar_function_with_context, eval_sequence_function};
use crate::semantics::{lowercase_function_name, native_routine_candidate};

type EvaluatedArguments = Vec<(Option<String>, Value)>;

mod arguments;
use arguments::MovedArguments;
mod named;
mod production;
mod temporal;
pub use named::builtin_named_args;
pub use production::{
    eval_bound_builtin_function_call, eval_builtin_function_call_with_control,
    eval_generated_function_call_with_control,
};

/// Execute a scalar function after its argument expressions have already been evaluated.
///
/// This is the shared SQL-semantics kernel used by both the parser AST evaluator and the physical scalar IR evaluator. Keeping dispatch here avoids converting a physical expression back into an AST [`crate::ast::Expr`] merely to reuse built-in, sequence, registered, or user-defined function behavior.
///
/// An unbound call recorded no input collation, so collation-dependent built-ins use the database default collation.
pub fn eval_function_call(
    name: &str,
    call_args: EvaluatedArguments,
    ctx: &EvalContext<'_>,
) -> Result<Value> {
    eval_function_call_inner(
        name,
        call_args,
        ctx,
        true,
        default_collation(),
        SequenceFunction::lookup(name),
        crate::catalog::builtin_routines::ValueOutput::for_call(name, None),
    )
}

/// Execute a call whose stored binding selects a built-in routine. Dynamic
/// runtime callbacks and SQL routines must not override this stable binding.
pub fn eval_builtin_function_call(
    name: &str,
    call_args: EvaluatedArguments,
    ctx: &EvalContext<'_>,
) -> Result<Value> {
    eval_function_call_inner(
        name,
        call_args,
        ctx,
        false,
        default_collation(),
        SequenceFunction::lookup(name),
        crate::catalog::builtin_routines::ValueOutput::for_call(name, None),
    )
}

fn default_collation() -> u32 {
    crate::ast::FunctionBinding::selected_input_collation(None)
}

#[expect(
    clippy::too_many_lines,
    reason = "builtin dispatch preserves arity, NULL, and error precedence"
)]
fn eval_function_call_inner(
    name: &str,
    call_args: EvaluatedArguments,
    ctx: &EvalContext<'_>,
    allow_dynamic_dispatch: bool,
    collation: u32,
    sequence: Option<SequenceFunction>,
    output: Option<crate::catalog::builtin_routines::ValueOutput>,
) -> Result<Value> {
    let identity = lowercase_function_name(name);
    let lower = native_routine_candidate(&identity);
    let _interval_style = super::interval_style::call_scope(
        output,
        &call_args,
        ctx.engine,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?;
    // JSON consumes typed datums directly, retaining numeric and record metadata.
    let call_args = if !matches!(
        output,
        Some(crate::catalog::builtin_routines::ValueOutput::JSON(_))
    ) && super::enums::observes_output(output, &call_args)
    {
        super::enums::render_call_arguments(
            ctx.engine.and_then(super::EngineHook::enum_labels),
            call_args,
        )?
    } else {
        call_args
    };
    if let Some(result) = random::eval_random_function(lower, &call_args, ctx) {
        return result;
    }
    let named = call_args.iter().any(|(name, _)| name.is_some());
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    let moved = MovedArguments::new(
        control.finish(call_args, control.empty_reservation())?,
        &control,
    )?;
    let evaluated = &*moved.values;

    if !named {
        if let Some(command) = crate::semantics::graph_commands::AgeLifecycleCommand::named(lower) {
            if let Some(result) = ctx
                .engine
                .filter(|_| allow_dynamic_dispatch)
                .and_then(|engine| engine.call_scalar_function(lower, evaluated))
            {
                return result;
            }
            return age_lifecycle_value(command, evaluated, ctx);
        }
    }

    if let Some(result) = super::current_time::eval_current_time(lower, evaluated, Some(ctx)) {
        return result;
    }

    if lower == "current_setting" {
        return super::session_settings::current_setting(evaluated, ctx);
    }
    if lower == "set_config" {
        return super::session_settings::set_config(evaluated, ctx);
    }
    if let Some(result) = super::session_sleep::eval_session_sleep(lower, evaluated, ctx) {
        return result;
    }

    if lower == "random" && !evaluated.is_empty() {
        return Err(SQLError::TypeMismatch("random takes no arguments".into()));
    }
    if lower == "setseed" {
        let [value] = evaluated else {
            return Err(SQLError::TypeMismatch("setseed takes 1 arg".into()));
        };
        let seed = to_f64(value)?;
        if !seed.is_finite() || !(-1.0..=1.0).contains(&seed) {
            return Err(SQLError::Routine {
                sqlstate: "22023".into(),
                message: format!("setseed parameter {seed} is out of allowed range [-1,1]"),
            });
        }
        let engine = ctx.engine.ok_or_else(|| {
            SQLError::Unsupported("setseed requires a logical engine session".into())
        })?;
        if !engine.set_random_seed(seed).map_err(SQLError::Internal)? {
            return Err(SQLError::Unsupported(
                "engine hook does not provide a session random stream".into(),
            ));
        }
        return Ok(Value::Str(String::new()));
    }

    if lower == "current_schema" {
        if !evaluated.is_empty() {
            return Err(SQLError::TypeMismatch(
                "current_schema takes no arguments".into(),
            ));
        }
        let schema = match ctx.engine {
            Some(engine) => engine.current_schema().map_err(SQLError::Internal)?,
            None => Some("public".to_string()),
        };
        return Ok(schema.map_or(Value::Null, Value::Str));
    }
    if lower == "current_schemas" {
        let [Value::Bool(include_implicit)] = evaluated else {
            return Err(SQLError::TypeMismatch(
                "current_schemas takes one boolean argument".into(),
            ));
        };
        let schemas = ctx
            .engine
            .map(|engine| engine.current_schemas(*include_implicit))
            .transpose()
            .map_err(SQLError::Internal)?
            .flatten()
            .unwrap_or_else(|| {
                let mut schemas = Vec::new();
                if *include_implicit {
                    schemas.push("pg_catalog".to_string());
                }
                schemas.push("public".to_string());
                schemas
            });
        return ArrayValue::try_new(schemas.into_iter().map(Value::Str).collect())
            .map(Value::Array)
            .ok_or_else(|| SQLError::TypeMismatch("invalid current_schemas result".into()));
    }
    if matches!(lower, "current_user" | "session_user") {
        if !evaluated.is_empty() {
            return Err(SQLError::TypeMismatch(format!(
                "{lower} takes no arguments"
            )));
        }
        let user = ctx
            .engine
            .map(|engine| {
                if lower == "current_user" {
                    engine.current_user()
                } else {
                    engine.session_user()
                }
            })
            .transpose()?
            .flatten()
            .unwrap_or_else(|| "uqa".to_string());
        return Ok(Value::Str(user));
    }
    let regobject_type = match lower {
        "to_regproc" => Some(crate::ast::ColumnType::Regproc),
        "to_regprocedure" => Some(crate::ast::ColumnType::Regprocedure),
        "to_regclass" => Some(crate::ast::ColumnType::Regclass),
        "to_regcollation" => Some(crate::ast::ColumnType::Regcollation),
        "to_regnamespace" => Some(crate::ast::ColumnType::Regnamespace),
        "to_regrole" => Some(crate::ast::ColumnType::Regrole),
        "to_regtype" => Some(crate::ast::ColumnType::Regtype),
        _ => None,
    };
    if let Some(regobject_type) = regobject_type {
        let [value] = evaluated else {
            return Err(SQLError::BadArity {
                name: lower.into(),
                expected: "1".into(),
                actual: evaluated.len(),
            });
        };
        let name = match value {
            Value::Null => return Ok(Value::Null),
            Value::Str(name) | Value::FixedChar(name) => name,
            value => {
                return Err(SQLError::TypeMismatch(format!(
                    "{lower} requires text, got {}",
                    value_type_name(value)
                )));
            }
        };
        let oid = ctx
            .engine
            .map(|engine| engine.resolve_regobject(&regobject_type, name))
            .transpose()?
            .flatten();
        return Ok(oid.map_or(Value::Null, Value::Int));
    }

    // Functions registered in the operator registry (text_match,
    // knn_match, ...) are dispatched by the relational/access-path
    // executor. JSONPath fts_match is the scalar exception.
    if crate::registry::is_registered(lower) {
        if lower == "fts_match" && jsonpath_candidate(evaluated) {
            return jsonpath_match(evaluated);
        }
        return Err(SQLError::Unsupported(format!(
            "scalar evaluation of `{name}` is not supported (use the function registry)"
        )));
    }

    let returns_set = crate::semantics::sets::validation::builtin_returns_set(lower);
    if named {
        let call_args = moved.into_pairs(&control)?;
        if !returns_set {
            if let Some(positional) = builtin_named_args(
                lower,
                &call_args,
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )? {
                return eval_scalar_function_with_context(&identity, &positional, ctx, collation);
            }
        }
        if let Some(engine) = ctx.engine.filter(|_| allow_dynamic_dispatch) {
            if let Some(result) = engine.call_user_function(&identity, &call_args) {
                return result;
            }
        }
        return Err(unresolved_call_error(&identity, &call_args, returns_set));
    }

    // Sequence functions use engine-owned session state and therefore precede pure built-in dispatch.
    if let Some(operation) = sequence {
        return eval_sequence_function(operation, evaluated, ctx);
    }
    if let Some(engine) = ctx
        .engine
        .filter(|engine| allow_dynamic_dispatch && engine.has_scalar_functions())
    {
        if let Some(result) = engine.call_scalar_function(
            crate::semantics::normalized_builtin_dispatch_name(&identity),
            evaluated,
        ) {
            return result;
        }
    }
    if let Some(result) = super::scalar_postgres::eval_bound_output(output, evaluated, &control) {
        return Ok(result?
            .into_uncontrolled()
            .expect("ordinary output operation"));
    }
    if let Some(crate::catalog::builtin_routines::ValueOutput::JSON(operation)) = output {
        let catalog = ctx.engine.map(super::EngineValueCatalog);
        return super::scalar_json::output(
            operation,
            evaluated,
            catalog
                .as_ref()
                .map(|value| value as &dyn super::SQLValueCatalog),
        );
    }
    if lower == "date_trunc" {
        if let Some(result) = super::time::truncate_session_zone(evaluated, ctx) {
            return result;
        }
    }
    if let Some(result) = temporal::extract_session_zone(lower, evaluated, ctx) {
        return result;
    }
    match eval_scalar_function_with_context(&identity, evaluated, ctx, collation) {
        // Unknown built-in: fall through to user-defined functions,
        // mirroring PostgreSQL's search-path order.
        Err(SQLError::UnknownFunction(_)) => {
            let call_args = moved.into_pairs(&control)?;
            if let Some(engine) = ctx.engine.filter(|_| allow_dynamic_dispatch) {
                if let Some(result) = engine.call_user_function(&identity, &call_args) {
                    return result;
                }
            }
            Err(unresolved_call_error(&identity, &call_args, returns_set))
        }
        other => other,
    }
}

fn age_lifecycle_value(
    command: crate::semantics::graph_commands::AgeLifecycleCommand,
    arguments: &[Value],
    context: &EvalContext<'_>,
) -> Result<Value> {
    context
        .engine
        .ok_or_else(|| {
            SQLError::Unsupported("AGE graph management requires a logical engine session".into())
        })?
        .call_age_lifecycle(command, arguments)
}

/// A call no scalar routine evaluated. A set-returning built-in exists but cannot produce the one value a scalar expression needs.
fn unresolved_call_error(
    name: &str,
    call_args: &[(Option<String>, Value)],
    returns_set: bool,
) -> SQLError {
    if returns_set {
        crate::semantics::sets::placement::set_valued_call_error()
    } else {
        unknown_function_error(name, call_args)
    }
}
