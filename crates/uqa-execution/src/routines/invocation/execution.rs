//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Execute concrete routine bodies under the caller's transaction and state guards.
use super::{context::RoutineInvocationContext, depth::DepthGuard};
use crate::routines::{
    transaction::RoutineTransactionGuard, CreateFunction, Interpreter, RoutineOutcome,
    TriggerRoutineContext,
};
use uqa_core::Value;
use uqa_sql::catalog::languages::RoutineLanguage;
use uqa_sql::{
    ast::RoutineInvocationBinding,
    routines::{
        invocation::specialized_definition, CompiledFunctionBody, RoutineBody, SQLUserFunction,
    },
    semantics::sets::placement_scope::SetPlacementScope,
    SQLError,
};

pub(super) fn execute_routine(
    context: &RoutineInvocationContext<'_>,
    function: &SQLUserFunction,
    bound: Vec<Value>,
    invocation: &RoutineInvocationBinding,
    allow_nonatomic: bool,
    record_target: Option<&[uqa_sql::routines::result_check::SQLFunctionResultColumn]>,
) -> Result<RoutineOutcome, SQLError> {
    execute_entry(
        context,
        function,
        bound,
        invocation,
        RoutineEntry::Invocation {
            allow_nonatomic,
            record_target,
            descriptions: None,
        },
    )
}

pub(super) fn execute_described_routine(
    context: &RoutineInvocationContext<'_>,
    function: &SQLUserFunction,
    bound: Vec<Value>,
    invocation: &RoutineInvocationBinding,
    record_target: Option<&[uqa_sql::routines::result_check::SQLFunctionResultColumn]>,
    descriptions: crate::routines::descriptions::RoutineBodyDescriptions<'_>,
) -> Result<RoutineOutcome, SQLError> {
    execute_entry(
        context,
        function,
        bound,
        invocation,
        RoutineEntry::Invocation {
            allow_nonatomic: false,
            record_target,
            descriptions: Some(descriptions),
        },
    )
}

enum RoutineEntry<'a> {
    Invocation {
        allow_nonatomic: bool,
        record_target: Option<&'a [uqa_sql::routines::result_check::SQLFunctionResultColumn]>,
        descriptions: Option<crate::routines::descriptions::RoutineBodyDescriptions<'a>>,
    },
    CatalogCallback,
}

pub(super) fn execute_catalog_routine(
    context: &RoutineInvocationContext<'_>,
    function: &SQLUserFunction,
    bound: Vec<Value>,
    invocation: &RoutineInvocationBinding,
) -> Result<RoutineOutcome, SQLError> {
    execute_entry(
        context,
        function,
        bound,
        invocation,
        RoutineEntry::CatalogCallback,
    )
}

fn invoke<T>(
    session: &dyn super::context::RoutineInvocationSession,
    function: &SQLUserFunction,
    definition: &CreateFunction,
    execute: impl FnOnce() -> Result<T, SQLError>,
) -> Result<T, SQLError> {
    let run = || super::scopes::with_routine_context(session, definition, execute);
    match session.function_statistics() {
        Some((statistics, tracking)) => statistics.invoke(tracking, function, run),
        None => run(),
    }
}

fn execute_entry(
    context: &RoutineInvocationContext<'_>,
    function: &SQLUserFunction,
    bound: Vec<Value>,
    invocation: &RoutineInvocationBinding,
    entry: RoutineEntry<'_>,
) -> Result<RoutineOutcome, SQLError> {
    let (allow_nonatomic, record_target, descriptions, require_execute) = match entry {
        RoutineEntry::Invocation {
            allow_nonatomic,
            record_target,
            descriptions,
        } => (allow_nonatomic, record_target, descriptions, true),
        RoutineEntry::CatalogCallback => (false, None, None, false),
    };
    let _guard = DepthGuard::enter(context.session)?;
    let _transition_scope = crate::mutation::triggers::enter_empty_transition_relation_scope();
    let specialized = specialized_definition(&function.def, invocation)?;
    let definition = specialized.as_ref().unwrap_or(&function.def);
    let nonatomic = allow_nonatomic
        && definition.is_procedure
        && !definition.security.security_definer
        && definition.config.is_empty();
    let _transaction_context = RoutineTransactionGuard::enter(context.runtime.session, nonatomic);
    if require_execute {
        uqa_sql::routines::security::ensure_routine_execute_privilege(
            context.authority,
            definition,
        )?;
    }
    // A SQL-standard body runs as it was stored; a body compiled from source text places its set-returning calls as a new statement does.
    let _placement = if matches!(function.body, RoutineBody::Bound(_)) {
        SetPlacementScope::stored_definition()
    } else {
        SetPlacementScope::compiled_source()
    };
    invoke(context.session, function, definition, || {
        if let uqa_sql::ast::FunctionBody::External(external) = &definition.body {
            let value = super::external::call(context, definition, external, &bound)?;
            return Ok(RoutineOutcome::scalar(value));
        }
        if definition.language == RoutineLanguage::Internal {
            return execute_internal(context, definition, &bound);
        }
        let body = compiled_body(context, function, definition)?;
        execute_compiled_body(
            context,
            function,
            definition,
            &body,
            bound,
            record_target,
            descriptions,
        )
    })
}

fn execute_internal(
    context: &RoutineInvocationContext<'_>,
    definition: &CreateFunction,
    bound: &[Value],
) -> Result<RoutineOutcome, SQLError> {
    let result = uqa_sql::ast::UserTypeIdentity::parse(
        uqa_sql::routines::declaration::result_type_name(definition),
    )
    .ok_or_else(|| {
        SQLError::Internal("internal constructor has no catalog result identity".into())
    })?;
    let routine_oid = definition
        .catalog_oid
        .ok_or_else(|| SQLError::Internal("generated constructor has no catalog OID".into()))?;
    let control = context
        .runtime
        .planning
        .unwrap_or_else(uqa_core::memory::ProductionControl::uncontrolled);
    let produced = uqa_sql::expr::evaluate_declared_range_constructor(
        result,
        routine_oid,
        bound,
        context.runtime.expressions,
        &control,
    )?;
    Ok(RoutineOutcome::scalar(produced.into_parts().0))
}

fn compiled_body(
    context: &RoutineInvocationContext<'_>,
    function: &SQLUserFunction,
    definition: &CreateFunction,
) -> Result<uqa_sql::routines::SharedRoutineBody, SQLError> {
    if definition.language == RoutineLanguage::PLpgSQL {
        let control = context
            .runtime
            .planning
            .unwrap_or_else(uqa_core::memory::ProductionControl::uncontrolled);
        if uqa_sql::routines::declaration::trigger_handler_type(&function.def, &control)?.is_some()
        {
            return Err(SQLError::Routine {
                sqlstate: "0A000".into(),
                message: "trigger functions can only be called as triggers".into(),
            });
        }
        context.session.plpgsql_body(
            function,
            definition,
            super::context::PLpgSQLCall::Routine(context.input_collation),
        )
    } else {
        context.lookup.routine_body(function).map_err(|error| {
            error.with_context(uqa_sql::routines::diagnostics::sql_context(
                definition,
                uqa_sql::routines::diagnostics::SQLRoutineStage::Startup,
            ))
        })
    }
}

fn execute_compiled_body(
    context: &RoutineInvocationContext<'_>,
    function: &SQLUserFunction,
    definition: &CreateFunction,
    compiled: &CompiledFunctionBody,
    bound: Vec<Value>,
    record_target: Option<&[uqa_sql::routines::result_check::SQLFunctionResultColumn]>,
    descriptions: Option<crate::routines::descriptions::RoutineBodyDescriptions<'_>>,
) -> Result<RoutineOutcome, SQLError> {
    match compiled {
        CompiledFunctionBody::PLpgSQL(parsed) => execute_plpgsql_language(
            context,
            definition,
            parsed,
            bound,
            record_target,
            descriptions,
        ),
        CompiledFunctionBody::SQL(statements) => execute_sql_language(
            context,
            function,
            definition,
            statements,
            &bound,
            record_target,
            descriptions,
        ),
    }
}

pub fn execute_trigger_routine(
    context: &RoutineInvocationContext<'_>,
    function: &SQLUserFunction,
    trigger: &TriggerRoutineContext,
) -> Result<Value, SQLError> {
    Ok(execute_trigger_routine_with_tuple(context, function, trigger)?.value)
}

pub fn execute_trigger_routine_with_tuple(
    context: &RoutineInvocationContext<'_>,
    function: &SQLUserFunction,
    trigger: &TriggerRoutineContext,
) -> Result<crate::routines::TriggerResult, SQLError> {
    with_trigger_interpreter(
        context,
        function,
        Some(i64::from(trigger.row_descriptor.relation_oid)),
        |mut interpreter, parsed| {
            interpreter.initialize_trigger_context(parsed, trigger)?;
            let inputs =
                crate::routines::trigger_tuple::TriggerInputs::capture(&interpreter, parsed);
            interpreter.run(&parsed.action)?;
            let outcome = interpreter.into_outcome();
            let tuple = inputs.returned(&outcome.value, &context.runtime)?;
            let value = crate::routines::shape_trigger_outcome(outcome, trigger, context.types)?;
            Ok(crate::routines::TriggerResult { value, tuple })
        },
    )
}

pub fn execute_event_trigger_routine(
    context: &RoutineInvocationContext<'_>,
    function: &SQLUserFunction,
    event: uqa_sql::catalog::events::DatabaseEvent,
    tag: uqa_sql::ast::CommandTag,
) -> Result<(), SQLError> {
    with_trigger_interpreter(context, function, None, |mut interpreter, parsed| {
        interpreter.initialize_event_trigger_context(parsed, event, tag)?;
        interpreter.run(&parsed.action)
    })
}

fn with_trigger_interpreter<T>(
    context: &RoutineInvocationContext<'_>,
    function: &SQLUserFunction,
    relation_oid: Option<i64>,
    run: impl FnOnce(Box<Interpreter<'_>>, &uqa_sql::plpgsql::PLpgSQLFunction) -> Result<T, SQLError>,
) -> Result<T, SQLError> {
    let _guard = DepthGuard::enter(context.session)?;
    let _transaction_context = RoutineTransactionGuard::enter(context.runtime.session, false);
    invoke(context.session, function, &function.def, || {
        let body = context.session.plpgsql_body(
            function,
            &function.def,
            super::context::PLpgSQLCall::Trigger(relation_oid),
        )?;
        let CompiledFunctionBody::PLpgSQL(parsed) = &**body else {
            return Err(SQLError::Unsupported(
                "only LANGUAGE plpgsql trigger functions are executable".into(),
            ));
        };
        run(
            Interpreter::new(context.runtime, &function.def, parsed, Vec::new())?,
            parsed,
        )
    })
}

fn execute_plpgsql_language(
    context: &RoutineInvocationContext<'_>,
    definition: &CreateFunction,
    parsed: &uqa_sql::plpgsql::PLpgSQLFunction,
    bound: Vec<Value>,
    record_target: Option<&[uqa_sql::routines::result_check::SQLFunctionResultColumn]>,
    descriptions: Option<crate::routines::descriptions::RoutineBodyDescriptions<'_>>,
) -> Result<RoutineOutcome, SQLError> {
    let mut interpreter = Interpreter::new(context.runtime, definition, parsed, bound)?;
    interpreter.set_descriptions(parsed, descriptions)?;
    interpreter.set_record_target(context.types, record_target);
    interpreter.run(&parsed.action)?;
    Ok(interpreter.into_outcome())
}

fn execute_sql_language(
    context: &RoutineInvocationContext<'_>,
    function: &SQLUserFunction,
    definition: &CreateFunction,
    plans: &[uqa_sql::plan::UnifiedPlan],
    bound: &[Value],
    record_target: Option<&[uqa_sql::routines::result_check::SQLFunctionResultColumn]>,
    descriptions: Option<crate::routines::descriptions::RoutineBodyDescriptions<'_>>,
) -> Result<RoutineOutcome, SQLError> {
    crate::routines::sql_body::execute_described_sql_language(
        context.runtime,
        context.types,
        &context.overloads,
        crate::routines::sql_body::SQLBody {
            input_collation: context.input_collation,
            function,
            definition,
            plans,
        },
        bound,
        record_target,
        descriptions,
    )
}
