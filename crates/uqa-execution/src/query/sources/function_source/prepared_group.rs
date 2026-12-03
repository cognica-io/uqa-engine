//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Successful function-scan descriptions retained by one correlated source.

use super::{
    deferred_function_rows, initialize_function_source, CteScope, FunctionProjection,
    FunctionSource, InitializedFunctionSource, PhysicalOperator, RowsFromOperator, SQLError,
    SQLParam, SharedFunctionCall, SourceContext, SourcePlan,
};
use crate::query::set_projection::SetFunctionRuntime;
use std::sync::{Arc, OnceLock};
use uqa_sql::routines::invocation::descriptions::RoutineDescriptionScope;

struct PreparedMember {
    schema: crate::RowSchema,
    call: SharedFunctionCall,
}

struct GroupDescription {
    scope: RoutineDescriptionScope,
    input_schema: crate::RowSchema,
    members: Vec<PreparedMember>,
    rows_schema: crate::RowSchema,
    _memory: Option<uqa_core::memory::MemoryReservation>,
}

#[derive(Default)]
pub(in crate::query::sources) struct PreparedFunctionGroup {
    description: OnceLock<GroupDescription>,
}

impl PreparedFunctionGroup {
    pub(in crate::query::sources) fn operator<'a, S: Clone + Send + Sync + 'static>(
        &self,
        context: &SourceContext<'a, S>,
        source: &SourcePlan,
        params: &'a [SQLParam],
        ctes: &CteScope<S>,
        runtime: &Arc<dyn SetFunctionRuntime + 'a>,
        outer: &crate::OwnedPhysicalRow,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        let resources = context.ctes.production_resources()?;
        self.build(
            source,
            params,
            FunctionProjection {
                emit_lock_origins: ctes.lock_identities.emit,
                control: resources.control(),
            },
            runtime,
            outer,
            |source| {
                initialize_function_source(
                    context,
                    source,
                    params,
                    ctes,
                    runtime,
                    Some(outer.clone()),
                    &resources.control(),
                )
            },
        )
    }

    fn build<'a>(
        &self,
        source: &SourcePlan,
        params: &'a [SQLParam],
        projection: FunctionProjection<'_>,
        runtime: &Arc<dyn SetFunctionRuntime + 'a>,
        outer: &crate::OwnedPhysicalRow,
        mut initialize: impl FnMut(
            &FunctionSource<'_>,
        ) -> Result<InitializedFunctionSource<'a>, SQLError>,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        let SourcePlan::FunctionGroup {
            functions,
            alias,
            column_aliases,
            ordinality,
        } = source
        else {
            unreachable!("prepared group requires a function group")
        };
        let first = functions
            .first()
            .ok_or_else(|| SQLError::Internal("ROWS FROM group has no functions".into()))?;
        let qualifier = alias.as_deref().unwrap_or(&first.output_name);
        let scope = runtime.routine_description_scope();
        let retained = self.description.get().filter(|saved| {
            scope
                .as_ref()
                .is_some_and(|scope| saved.scope.matches(scope))
                && saved.input_schema == outer.schema
        });
        let cacheable = self.description.get().is_none()
            && scope.is_some()
            && functions
                .iter()
                .all(|function| function.binding.is_some() && function.column_types.is_empty());
        let operator = RowsFromOperator::from_described_members(
            functions.len(),
            *ordinality,
            retained.map(|saved| &saved.rows_schema),
            &projection.control,
            |index| {
                let source = FunctionSource::group_member(&functions[index]);
                let initialized = match retained {
                    Some(saved) => {
                        saved.members[index].reopen(runtime, params, outer, &projection.control)?
                    }
                    None => initialize(&source)?,
                };
                let member = if cacheable {
                    initialized.prepared.as_ref().map(|call| PreparedMember {
                        schema: initialized.schema.clone(),
                        call: Arc::clone(call),
                    })
                } else {
                    None
                };
                Ok((initialized.operator(&source, None, projection)?, member))
            },
        )?;
        projection.group(operator, qualifier, column_aliases, None, |group| {
            let Some(scope) = scope.filter(|scope| {
                cacheable
                    && runtime
                        .routine_description_scope()
                        .is_some_and(|current| scope.matches(&current))
            }) else {
                return Ok(());
            };
            if !group.descriptions().all(Option::is_some) {
                return Ok(());
            }
            // The member scans and their complete projected output already own their memory. The reusable descriptions can consume only the remaining capacity.
            let mut buffer = uqa_core::memory::ProductionVec::new(projection.control);
            match buffer.reserve(functions.len()) {
                Ok(()) => (),
                Err(uqa_core::ValueRetentionError::Memory(_)) => return Ok(()),
                Err(error) => return Err(error.into()),
            }
            let (mut members, memory) = buffer.finish()?.into_parts();
            for member in group.descriptions().flatten() {
                projection.control.check()?;
                members.push(PreparedMember {
                    schema: member.schema.clone(),
                    call: Arc::clone(&member.call),
                });
            }
            let _ = self.description.set(GroupDescription {
                scope,
                input_schema: outer.schema.clone(),
                members,
                rows_schema: group.row_schema().clone(),
                _memory: memory,
            });
            Ok(())
        })
    }
}

impl PreparedMember {
    fn reopen<'a>(
        &self,
        runtime: &Arc<dyn SetFunctionRuntime + 'a>,
        params: &'a [SQLParam],
        outer: &crate::OwnedPhysicalRow,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<InitializedFunctionSource<'a>, SQLError> {
        Ok(InitializedFunctionSource {
            schema: self.schema.clone(),
            rows: deferred_function_rows(
                Arc::clone(&self.call),
                Arc::clone(runtime),
                params,
                Some(outer.clone()),
                self.schema.len(),
                control,
            )?,
            prepared: None,
        })
    }
}

#[cfg(test)]
#[path = "tests/group.rs"]
mod tests;
