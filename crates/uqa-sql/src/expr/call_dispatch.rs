//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scalar call dispatch after arguments have been normalized and evaluated.

use crate::catalog::builtin_routines::CatalogScalar;
use uqa_core::Value;

use crate::catalog::builtin_routines::SequenceFunction;
use crate::error::{Result, SQLError};

use super::context::EvalContext;
use super::diagnostics::{unknown_function_error, value_type_name};
use super::scalar_dispatch::{eval_scalar_function_with_context, eval_sequence_function};
use crate::semantics::{lowercase_function_name, native_routine_candidate};

type EvaluatedArguments = Vec<(Option<String>, Value)>;

mod age;
mod arguments;
use arguments::MovedArguments;
mod named;
pub(super) use named::select_slots;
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
    eval_function_call_inner(name, call_args, ctx, true, default_collation(), None)
}

/// Execute a call whose stored binding selects a built-in routine. Dynamic
/// runtime callbacks and SQL routines must not override this stable binding.
pub fn eval_builtin_function_call(
    name: &str,
    call_args: EvaluatedArguments,
    ctx: &EvalContext<'_>,
) -> Result<Value> {
    eval_function_call_inner(name, call_args, ctx, false, default_collation(), None)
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
    binding: Option<&crate::ast::FunctionBinding>,
) -> Result<Value> {
    let sequence = SequenceFunction::for_call(name, binding);
    let output = crate::catalog::builtin_routines::ValueOutput::for_call(name, binding);
    let identity = lowercase_function_name(name);
    let lower = native_routine_candidate(&identity);
    let _output_scope = super::temporal_output::call_scope(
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
    if let Some(op) = crate::catalog::builtin_routines::SessionValue::for_call(name, binding) {
        if call_args.is_empty() {
            if let Some(result) = super::current_time::session_value(op, Some(ctx)) {
                return result;
            }
        } else if op != crate::catalog::builtin_routines::SessionValue::Random {
            return Err(SQLError::BadArity {
                name: lower.into(),
                expected: "0".into(),
                actual: call_args.len(),
            });
        }
    }
    let named = call_args.iter().any(|(name, _)| name.is_some());
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    if let Some(value) =
        super::json::selected_scalar(name, binding, &call_args, ctx.engine, &control)
    {
        return Ok(value?
            .into_uncontrolled()
            .expect("ordinary selected JSON result"));
    }
    let moved = MovedArguments::new(
        control.finish(call_args, control.empty_reservation())?,
        &control,
    )?;
    let evaluated = &*moved.values;
    if let (false, [value]) = (named, evaluated) {
        if let Some(ty) =
            crate::catalog::builtin_routines::BuiltinRoutineCatalogEntry::type_output_for_call(
                name, binding,
            )
        {
            return Ok(production::type_output(ty, value, ctx, &control)?
                .into_uncontrolled()
                .expect("ordinary type output"));
        }
    }

    if !named {
        if let Some(command) = crate::semantics::graph_commands::AGELifecycleCommand::named(lower) {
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

    if let Some(signature) =
        crate::catalog::builtin_routines::datetime::DateTimeSignature::for_call(
            name,
            binding,
            evaluated.len(),
        )
        .filter(|_| !named)
    {
        return Ok(
            super::time::datetime(signature.operation, evaluated, ctx.engine, &control)?
                .into_uncontrolled()
                .expect("ordinary date and time result"),
        );
    }
    if let Some(result) = super::current_time::eval_current_time(lower, evaluated, Some(ctx)) {
        return result;
    }

    if let Some(result) = session_function(name, binding, evaluated, ctx) {
        return result;
    }
    if let Some(result) = super::session_sleep::eval_session_sleep(lower, evaluated, ctx) {
        return result;
    }

    if lower == "random" && !evaluated.is_empty() {
        return Err(SQLError::TypeMismatch("random takes no arguments".into()));
    }
    let catalog_op = CatalogScalar::for_call(name, binding);
    if let Some(operation @ (CatalogScalar::CurrentSchema | CatalogScalar::CurrentSchemas)) =
        catalog_op
    {
        return operation.search_path_value(evaluated, |implicit| {
            if let Some(engine) = ctx.engine {
                if operation == CatalogScalar::CurrentSchema {
                    return Ok(engine
                        .current_schema()
                        .map_err(SQLError::Internal)?
                        .into_iter()
                        .collect());
                }
                if let Some(path) = engine
                    .current_schemas(implicit)
                    .map_err(SQLError::Internal)?
                {
                    return Ok(path);
                }
            }
            let mut path = Vec::new();
            if implicit {
                path.push(crate::catalog::PG_CATALOG_SCHEMA.to_owned());
            }
            path.push(crate::catalog::PUBLIC_SCHEMA.to_owned());
            Ok(path)
        });
    }
    if let Some(ty) = catalog_op.and_then(CatalogScalar::regobject_type) {
        return resolve_oid_alias(&ty, lower, evaluated, |ty, input| {
            Ok(ctx
                .engine
                .map(|engine| engine.resolve_regobject(ty, input))
                .transpose()?
                .flatten())
        });
    }

    // Functions registered in the operator registry (text_match,
    // knn_match, ...) are dispatched by the relational/access-path
    // executor.
    if crate::registry::is_registered(lower) {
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
    if let Some(call) =
        crate::catalog::builtin_routines::StandardFunction::native(name, binding, evaluated.len())
            .filter(|_| !named)
    {
        return Ok(
            super::scalar_core::standard(call, evaluated, Some(ctx), collation, &control)?
                .into_uncontrolled()
                .expect("ordinary SQL function result"),
        );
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
    command: crate::semantics::graph_commands::AGELifecycleCommand,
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

/// Shared argument and result semantics for the catalog's OID alias lookups.
pub fn resolve_oid_alias(
    ty: &crate::ColumnType,
    lower: &str,
    evaluated: &[Value],
    lookup: impl FnOnce(&crate::ColumnType, &str) -> Result<Option<i64>>,
) -> Result<Value> {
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

    Ok(lookup(ty, name)?.map_or(Value::Null, Value::Int))
}

pub(super) fn session_function(
    name: &str,
    binding: Option<&crate::ast::FunctionBinding>,
    values: &[Value],
    ctx: &EvalContext<'_>,
) -> Option<Result<Value>> {
    use crate::catalog::builtin_routines::SessionFunction;
    let (op, entry) = SessionFunction::signature(name, binding, values.len())?;
    if entry.strict && values.iter().any(|v| matches!(v, Value::Null)) {
        return Some(Ok(Value::Null));
    }
    Some(match op {
        SessionFunction::CurrentUser | SessionFunction::SessionUser => ctx
            .engine
            .map(|engine| match op {
                SessionFunction::CurrentUser => engine.current_user(),
                _ => engine.session_user(),
            })
            .transpose()
            .map(|role| {
                Value::Str(
                    role.flatten()
                        .unwrap_or_else(|| uqa_core::catalog_role::INITIAL_ROLE_NAME.to_owned()),
                )
            }),
        SessionFunction::ReadSetting => super::session_settings::current_setting(values, ctx),
        SessionFunction::WriteSetting => super::session_settings::set_config(values, ctx),
        SessionFunction::Version => super::scalar_postgres::version(values),
        SessionFunction::Database => Ok(super::scalar_postgres::database_name()),
        SessionFunction::Seed => super::random::set_seed(values, ctx),
    })
}
