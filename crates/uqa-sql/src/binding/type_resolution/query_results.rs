//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Successful subquery bindings within one clause-validation invocation.

use crate::binding::preparation::{AnalysisIdentity, AnalysisMap};
use crate::production::Buffer;
use std::cell::RefCell;
use uqa_core::memory::{OwnedMap, ProductionControl};

use super::{
    QueryFunctionTypeResolver, QueryPlan, RoutineResolution, RowSchema, SQLError, SQLParam,
    ScalarExpr, SchemaScope,
};

struct QueryResult {
    input: RowSchema,
    output: RowSchema,
}

/// Direct children of one stored query have already been bound against their lexical inputs.
#[derive(Default)]
pub(in crate::binding) struct StoredQueryOutputs(
    AnalysisMap<AnalysisIdentity<QueryPlan>, QueryResult>,
);

impl StoredQueryOutputs {
    pub(in crate::binding) fn new(control: &ProductionControl<'_>) -> Self {
        Self(AnalysisMap::new(control))
    }

    pub(in crate::binding) fn record(
        &mut self,
        query: &QueryPlan,
        input: RowSchema,
        output: RowSchema,
    ) -> Result<(), SQLError> {
        self.0
            .insert(AnalysisIdentity::from(query), QueryResult { input, output })?;
        Ok(())
    }

    fn get(&self, query: &QueryPlan, input: &RowSchema) -> Option<&RowSchema> {
        self.0
            .get(&AnalysisIdentity::from(query))
            .filter(|result| result.input == *input)
            .map(|result| &result.output)
    }

    pub(in crate::binding) fn install(self, scope: &mut SchemaScope) -> StoredQueryScope<'_> {
        let previous = std::mem::replace(&mut scope.stored_query_outputs, self);
        StoredQueryScope { scope, previous }
    }
}

pub(in crate::binding) struct StoredQueryScope<'a> {
    pub(in crate::binding) scope: &'a mut SchemaScope,
    previous: StoredQueryOutputs,
}

impl Drop for StoredQueryScope<'_> {
    fn drop(&mut self) {
        std::mem::swap(&mut self.scope.stored_query_outputs, &mut self.previous);
    }
}

/// The caller retains one analysis scope for these clauses. Parameters, routines and the borrowed query arena cannot change, and every hit additionally requires the complete lexical input schema. Results are discarded when that invocation ends; errors are never retained.
pub(in crate::binding) struct ValidatedSubqueries<'r, 'a> {
    pub(in crate::binding) routines: &'r dyn RoutineResolution,
    pub(in crate::binding) plans: &'a [QueryPlan],
    pub(in crate::binding) params: &'a [SQLParam],
    results: Option<RefCell<OwnedMap<usize, QueryResult>>>,
}

impl<'r, 'a> ValidatedSubqueries<'r, 'a> {
    pub(in crate::binding) fn new(
        routines: &'r dyn RoutineResolution,
        plans: &'a [QueryPlan],
        params: &'a [SQLParam],
    ) -> Self {
        Self {
            routines,
            plans,
            params,
            results: None,
        }
    }

    pub(in crate::binding) fn retaining(mut self) -> Self {
        self.results = Some(RefCell::new(OwnedMap::new()));
        self
    }

    pub(in crate::binding) fn resolver(
        &self,
        scope: &mut SchemaScope,
        expressions: &[ScalarExpr],
        input: &RowSchema,
    ) -> Result<QueryFunctionTypeResolver<'r>, SQLError> {
        let owner = scope.control().capture();
        let control = owner.control();
        control.check()?;
        let mut referenced = OwnedMap::new();
        for expression in expressions {
            expression.try_visit(&mut |node| {
                control.check()?;
                if let ScalarExpr::ScalarSubquery(index)
                | ScalarExpr::ArraySubquery(index)
                | ScalarExpr::Exists {
                    subquery: index, ..
                }
                | ScalarExpr::InSubquery {
                    subquery: index, ..
                }
                | ScalarExpr::QuantifiedSubquery {
                    subquery: index, ..
                } = node
                {
                    if let Some(budget) = control.budget() {
                        referenced.insert_budgeted(*index, (), budget)?;
                    } else {
                        referenced.insert(*index, ());
                    }
                }
                Ok::<_, SQLError>(true)
            })?;
        }
        let mut schemas = if referenced.is_empty() {
            None
        } else {
            let mut schemas = Buffer::new(&control);
            for _ in self.plans {
                schemas.push(None, &control)?;
            }
            Some(schemas)
        };
        for (index, ()) in &referenced {
            control.check()?;
            let plan = self.plans.get(*index).ok_or_else(|| {
                SQLError::Internal(format!("scalar subquery slot {index} is out of bounds"))
            })?;
            let previous = self.results.as_ref().and_then(|results| {
                results
                    .borrow()
                    .get(index)
                    .filter(|result| result.input == *input)
                    .map(|result| result.output.clone())
            });
            let previous =
                previous.or_else(|| scope.stored_query_outputs.get(plan, input).cloned());
            let output = if let Some(output) = previous {
                output
            } else {
                let output = scope.bind_query(self.routines, plan, self.params, Some(input))?;
                if let Some(results) = &self.results {
                    let mut results = results.borrow_mut();
                    let result = QueryResult {
                        input: input.clone(),
                        output: output.clone(),
                    };
                    if let Some(budget) = control.budget() {
                        results.insert_budgeted(*index, result, budget)?;
                    } else {
                        results.insert(*index, result);
                    }
                }
                output
            };
            schemas
                .as_mut()
                .expect("referenced queries allocate outputs")[*index] = Some(output);
        }
        Ok(QueryFunctionTypeResolver {
            routines: self.routines,
            scalar_subquery_schemas: schemas,
            defer_routine_namespace_errors: false,
        })
    }
}
