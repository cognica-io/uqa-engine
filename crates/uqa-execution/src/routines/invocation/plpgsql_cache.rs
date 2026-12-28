//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Procedural preparations live with a routine version and its concrete invocation type.
use super::bodies::{routine_identity, CompiledRoutine, SessionRoutineBodies};
use super::context::PLpgSQLCall;
use crate::routines::preparation::PLpgSQLPreparations;
use std::sync::Arc;
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    ast::CreateFunction,
    plpgsql::{PLpgSQLDatum, PLpgSQLFunction},
    routines::{CompiledFunctionBody, SQLUserFunction},
    type_resolution::canonical_routine_type_name_with_control,
    SQLError,
};

pub(super) struct PreparedBody {
    arguments: Produced<Vec<String>>,
    call: PLpgSQLCall,
    body: uqa_sql::routines::SharedRoutineBody,
    preparations: Arc<PLpgSQLPreparations>,
}
impl PreparedBody {
    fn new(
        body: uqa_sql::routines::SharedRoutineBody,
        arguments: Produced<Vec<String>>,
        call: PLpgSQLCall,
        preparations: Arc<PLpgSQLPreparations>,
    ) -> Self {
        Self {
            arguments,
            call,
            body,
            preparations,
        }
    }
}
impl SessionRoutineBodies {
    /// Reuse a validator compilation only for matching concrete arguments and
    /// ordinary invocation. Trigger relation descriptors have separate plans.
    pub fn plpgsql_body(
        &self,
        function: &SQLUserFunction,
        definition: &CreateFunction,
        call: PLpgSQLCall,
        control: &ProductionControl<'_>,
        compile: impl FnOnce(&CreateFunction) -> Result<CompiledFunctionBody, SQLError>,
    ) -> Result<uqa_sql::routines::SharedRoutineBody, SQLError> {
        let identity = routine_identity(function)?;
        let version = function.definition_version()?;
        let mut arguments = ProductionVec::new(*control);
        arguments.reserve(definition.params.len())?;
        for parameter in &definition.params {
            arguments.push_produced(canonical_routine_type_name_with_control(
                &parameter.type_name,
                control,
            )?)?;
        }
        let arguments = arguments.finish()?;
        {
            let mut bodies = self.compiled.lock();
            if let Some(compiled) = bodies.get_mut(&identity).filter(|c| c.version == version) {
                if let Some(cached) = compiled
                    .plpgsql
                    .values()
                    .find(|p| p.arguments.as_slice() == arguments.as_slice() && p.call == call)
                {
                    return Ok(Arc::clone(&cached.body));
                }
                if let Some(body) = compiled
                    .body
                    .as_ref()
                    .filter(|_| call == PLpgSQLCall::Routine(None))
                {
                    let body = Arc::clone(body);
                    // A validator body has one preparation owner even when an
                    // equivalent signature spelling is used at invocation.
                    if compatible_validator(&body, &arguments, &function.def, control)?
                        && !compiled
                            .plpgsql
                            .values()
                            .any(|p| Arc::ptr_eq(&p.body, &body))
                    {
                        compiled.retain_preparation(
                            Arc::clone(&body),
                            arguments,
                            call,
                            &self.procedural,
                            control,
                        )?;
                        return Ok(body);
                    }
                }
            }
        }
        let mut body = compile(definition)?;
        if let (CompiledFunctionBody::PLpgSQL(parsed), PLpgSQLCall::Routine(collation)) =
            (&mut body, call)
        {
            parsed.input_collation = collation;
        }
        let body = body.shared();
        let mut bodies = self.compiled.lock();
        let compiled = CompiledRoutine::entry(&mut bodies, identity, version);
        if let Some(cached) = compiled
            .plpgsql
            .values()
            .find(|p| p.arguments.as_slice() == arguments.as_slice() && p.call == call)
        {
            return Ok(Arc::clone(&cached.body));
        }
        compiled.retain_preparation(
            Arc::clone(&body),
            arguments,
            call,
            &self.procedural,
            control,
        )?;
        Ok(body)
    }

    /// Interpreter clones share preparation only with their owning compilation.
    /// Anonymous blocks and detached old activations receive activation-local state.
    pub fn plpgsql_preparations(
        &self,
        definition: &CreateFunction,
        parsed: &PLpgSQLFunction,
        control: &ProductionControl<'_>,
    ) -> Result<Arc<PLpgSQLPreparations>, SQLError> {
        control.check()?;
        if let Some(identity) = definition.object_id {
            let bodies = self.compiled.lock();
            if let Some(compiled) = bodies.get(&identity) {
                for entry in compiled.plpgsql.values() {
                    if matches!(&**entry.body, CompiledFunctionBody::PLpgSQL(body) if body.compilation.same(&parsed.compilation))
                    {
                        return Ok(Arc::clone(&entry.preparations));
                    }
                }
            }
        }
        self.procedural.register(control)
    }
}
fn compatible_validator(
    body: &CompiledFunctionBody,
    arguments: &[String],
    declared: &CreateFunction,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let CompiledFunctionBody::PLpgSQL(parsed) = body else {
        return Ok(false);
    };
    for (index, expected) in arguments.iter().enumerate() {
        control.check()?;
        let actual = match parsed.datums.get(index) {
            Some(PLpgSQLDatum::Var(var)) => Some(var.type_name.as_str()),
            Some(PLpgSQLDatum::Rec { .. }) => declared
                .params
                .get(index)
                .map(|parameter| parameter.type_name.as_str()),
            _ => None,
        };
        let Some(actual) = actual else {
            return Ok(false);
        };
        if canonical_routine_type_name_with_control(actual, control)?.as_str() != expected {
            return Ok(false);
        }
    }
    Ok(true)
}

impl CompiledRoutine {
    fn retain_preparation(
        &mut self,
        body: uqa_sql::routines::SharedRoutineBody,
        arguments: Produced<Vec<String>>,
        call: PLpgSQLCall,
        registry: &crate::routines::preparation::PLpgSQLPreparationRegistry,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        control.check()?;
        let key = Arc::as_ptr(&body) as usize;
        let produce = || -> Result<PreparedBody, SQLError> {
            Ok(PreparedBody::new(
                body,
                arguments,
                call,
                registry.register(control)?,
            ))
        };
        if let Some(budget) = control.budget() {
            self.plpgsql.insert_budgeted_with(key, budget, produce)?;
        } else {
            self.plpgsql.insert(key, produce()?);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
