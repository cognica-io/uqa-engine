//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Positional demand through analyzed join namespaces before scalar simplification.

mod commands;
mod ctes;
mod positions;
mod references;
mod sources;
#[cfg(test)]
mod tests;

use super::{OptimizerConfig, OutputPruningContext};
use crate::{AggregateClassifier, QueryPlan, RelationalPlan, SourcePlan};
use positions::Demand;
use uqa_core::{
    memory::{Produced, ProductionControl},
    RelationIdentity, RelationName,
};
use uqa_sql::{
    plan::{MutableExecutablePlan, MutableQueryPlan},
    SQLError,
};

pub(super) fn prune<'catalog>(
    plan: MutableExecutablePlan,
    config: &OptimizerConfig<'catalog>,
    aggregates: &dyn AggregateClassifier,
    storage: ProductionControl<'catalog>,
) -> Result<MutableExecutablePlan, SQLError> {
    Context {
        config,
        aggregates,
        storage,
        ctes: None,
    }
    .statement(plan)
}

struct Context<'a, 'catalog> {
    config: &'a OptimizerConfig<'catalog>,
    aggregates: &'a dyn AggregateClassifier,
    storage: ProductionControl<'catalog>,
    ctes: Option<&'a ctes::Scope<'a, 'catalog>>,
}

struct QueryDemand<'a, 'catalog> {
    scope: ctes::Scope<'a, 'catalog>,
    order: Produced<Vec<usize>>,
    source: Option<Demand<'catalog>>,
}

impl<'a, 'catalog> Context<'a, 'catalog> {
    fn visible_cte(&self, name: &str) -> bool {
        self.ctes
            .is_some_and(|scope| scope.find(RelationName::decoded(name)).is_some())
    }

    fn referenced_cte(&self, reference: &str) -> Option<&ctes::CTEDemand<'catalog>> {
        let reference = RelationIdentity::borrowed_reference(reference)?;
        if reference.schema.is_some() {
            return None;
        }
        self.ctes?.find(reference.name)
    }

    fn prune_positions(
        &self,
        query: MutableQueryPlan,
        required: &dyn Fn(usize) -> bool,
    ) -> Result<MutableQueryPlan, SQLError> {
        let routines = self.config.routine_inlining.as_ref();
        let visible_ctes = |name: &str| self.visible_cte(name);
        let context = OutputPruningContext {
            production: self.config.production,
            aggregates: self.aggregates,
            routines: routines.map(|scope| scope.routines),
            volatility: routines.map(|scope| scope.volatility),
            visible_ctes: &visible_ctes,
        };
        super::derived_projection::owned::prune_plan_positions(
            query,
            required,
            None,
            context,
            self.storage,
        )
    }

    fn statement(&self, plan: MutableExecutablePlan) -> Result<MutableExecutablePlan, SQLError> {
        self.config.production.check()?;
        Ok(match plan {
            MutableExecutablePlan::Query(query) => MutableExecutablePlan::Query(self.query(query)?),
            MutableExecutablePlan::Command(command) => {
                MutableExecutablePlan::Command(self.command(command)?)
            }
        })
    }

    // CTE scheduling and wildcard or qualified references can fail before any source ownership moves.
    fn query_demand(&self, query: &QueryPlan) -> Result<QueryDemand<'a, 'catalog>, SQLError> {
        let control = self.config.production;
        control.check()?;
        let (scope, order) = ctes::Scope::query(query, self.config, self.ctes)?;
        let source = self.source_demand(query)?;
        Ok(QueryDemand {
            scope,
            order,
            source,
        })
    }

    fn source_demand(&self, query: &QueryPlan) -> Result<Option<Demand<'catalog>>, SQLError> {
        let control = self.config.production;
        let source = match (&query.root, &query.analyzed_source) {
            (RelationalPlan::QueryBlock(block), Some(analysis)) => {
                let mut demand = Demand::new(control);
                let mut references = references::References::new(&analysis.schema, &mut demand);
                references::visit_query_inputs_with_control(block, &control, &mut |expr| {
                    references.expression(expr, &block.subqueries)
                })?;
                Some(demand)
            }
            _ => None,
        };
        Ok(source)
    }

    fn query(&self, query: MutableQueryPlan) -> Result<MutableQueryPlan, SQLError> {
        let QueryDemand {
            scope,
            order,
            mut source,
        } = self.query_demand(&query)?;
        let context = Context {
            ctes: Some(&scope),
            ..*self
        };
        let query = query.try_map_query_inputs(
            &self.storage,
            &self.config.production,
            |mut query, slot| {
                let inputs = if slot.is_some() && !query.ctes.is_empty() {
                    // Resolve all consumers of these local declarations before pruning them.
                    query = context.query(query)?;
                    None
                } else {
                    let demand = if slot.is_some() {
                        context.source_demand(&query)?
                    } else {
                        source.take()
                    };
                    if let Some(demand) = demand {
                        query = query.map_source_with_parent(&self.storage, |parent, source| {
                            let analysis = parent
                                .analyzed_source
                                .as_ref()
                                .expect("analyzed query input");
                            let RelationalPlan::QueryBlock(block) = &parent.root else {
                                unreachable!("query block demand")
                            };
                            context.source(source, analysis, &demand, &block.subqueries)
                        })?;
                    }
                    Some(query.root_inputs())
                };
                Ok::<_, SQLError>((query, inputs.into_iter().flatten()))
            },
            Ok,
        )?;
        context.cte_definitions(query, &order)
    }

    fn cte_definitions(
        &self,
        mut query: MutableQueryPlan,
        order: &[usize],
    ) -> Result<MutableQueryPlan, SQLError> {
        let control = &self.config.production;
        for &index in order.iter().rev() {
            control.check()?;
            let cte = &query.ctes[index];
            let scope = self.ctes.expect("query CTE scope");
            let demand = scope.local(&cte.name);
            scope.set_visible(&query.ctes, index, cte.recursive, *control)?;
            query = query.map_cte(index, &self.storage, |body| match body {
                MutableExecutablePlan::Query(mut query) => {
                    if demand.observed.get() {
                        let retained = demand.positions.borrow();
                        if let Some(positions) = retained.as_ref() {
                            query = self
                                .prune_positions(query, &|position| positions.contains(position))?;
                        }
                    }
                    Ok(MutableExecutablePlan::Query(self.query(query)?))
                }
                MutableExecutablePlan::Command(command) => {
                    scope.retain_visible_values(*control)?;
                    Ok(MutableExecutablePlan::Command(self.command(command)?))
                }
            })?;
        }
        Ok(query)
    }
}
