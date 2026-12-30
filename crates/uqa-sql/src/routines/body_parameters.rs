//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The parameters a SQL routine's body names, by name or by position, as `PostgreSQL`'s parser resolves them in each statement of the body.

use super::{
    body_validation::routine_parameter_values,
    compilation::{lower_sql_routine_statement, RoutineCompilationContext, SQLRoutineLowering},
};
use crate::{
    ast::{CreateFunction, FunctionBody, FunctionParam, FunctionParamMode, Statement},
    binding::{record_definition_parameters, RoutineParameterScope},
    catalog::stored_ast::visit_stored_statement_expressions,
    SQLError, SQLParam,
};

mod production;
pub use production::sql_body_parameter_scope_with_control;

/// The parameters a SQL body can name: the routine's input parameters, which `get_func_input_arg_names` lists.
#[must_use]
pub fn sql_body_parameters(
    def: &CreateFunction,
) -> impl DoubleEndedIterator<Item = &FunctionParam> + Clone {
    def.identity_params()
}

/// Whether the body can name `parameter`: an input parameter. A procedure's output parameter takes a placeholder in `CALL` but is not a parameter of its body.
#[must_use]
pub const fn is_sql_body_parameter(parameter: &FunctionParam) -> bool {
    matches!(
        parameter.mode,
        FunctionParamMode::In | FunctionParamMode::InOut | FunctionParamMode::Variadic
    )
}

/// The names a SQL body gives its input parameters, in order. A body given as a string names each by its own name; a SQL-standard body names the input at position `n` by the parameter declared at position `n` among all parameters, as `interpret_AS_clause` names them, so an input that follows an output parameter goes by that output parameter's name.
#[must_use]
pub fn sql_body_parameter_names(def: &CreateFunction) -> Vec<String> {
    match def.body {
        FunctionBody::Statements(_) => def
            .sql_body_parameters()
            .map(|parameter| parameter.name.to_string())
            .collect(),
        FunctionBody::Source(_) | FunctionBody::External(_) => sql_body_parameters(def)
            .map(|parameter| parameter.name.clone())
            .collect(),
    }
}

/// The scope of the parameters a SQL body names, typed as `params` types them.
pub fn sql_body_parameter_scope(
    def: &CreateFunction,
    params: &[SQLParam],
) -> Result<RoutineParameterScope, SQLError> {
    sql_body_parameter_scope_with_control(
        def,
        params,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
}

/// Record in the statements of a SQL-standard body each name that resolves to a parameter, as the positional parameter it names, so that a later change to the relations the body reads cannot take the name: `PostgreSQL` stores the analyzed statements, in which a parameter reference stays a parameter. Returns whether a statement changed.
pub fn record_sql_standard_body_parameters(
    context: &RoutineCompilationContext<'_>,
    def: &mut CreateFunction,
) -> Result<bool, SQLError> {
    let FunctionBody::Statements(statements) = &def.body else {
        return Ok(false);
    };
    let recording = ParameterRecording::new(context, def)?;
    let mut recorded = statements.clone();
    let mut changed = false;
    for statement in &mut recorded {
        changed |= recording.record(context, statement)?;
    }
    if changed {
        def.body = FunctionBody::Statements(recorded);
    }
    Ok(changed)
}

/// A SQL-standard body stores each resolved parameter position at definition time.
pub(super) struct ParameterRecording {
    scope: RoutineParameterScope,
    params: Vec<SQLParam>,
}

impl ParameterRecording {
    pub(super) fn new(
        context: &RoutineCompilationContext<'_>,
        def: &CreateFunction,
    ) -> Result<Self, SQLError> {
        let params = routine_parameter_values(context.types, def);
        Ok(Self {
            scope: sql_body_parameter_scope(def, &params)?,
            params,
        })
    }
    pub(super) fn record(
        &self,
        context: &RoutineCompilationContext<'_>,
        statement: &mut Statement,
    ) -> Result<bool, SQLError> {
        let mut has_candidate = false;
        visit_stored_statement_expressions(statement, &mut |expr| {
            has_candidate |= self.scope.definition_candidate(expr)?.is_some();
            Ok(())
        })?;
        if !has_candidate {
            return Ok(false);
        }
        let plan = lower_sql_routine_statement(
            context,
            statement.clone(),
            SQLRoutineLowering {
                bind_catalog_dependencies: true,
                persisted_definition: false,
                preserve_target_expressions: true,
            },
        )?;
        let snapshot = context.catalog.binding_snapshot()?;
        record_definition_parameters(
            context.routines,
            &plan,
            &self.params,
            &snapshot.context(),
            &self.scope,
            statement,
        )
    }
}
