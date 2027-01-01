//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{CommandPlan, SQLError, SQLResult, UnifiedPlan, UnifiedPlanExecutor};
use uqa_sql::explain::ExplainSettings;

mod consumer;
mod serialization;

struct Planning {
    scope: crate::query::diagnostics::DiagnosticsScope,
    started: std::time::Instant,
}

impl<S: Clone + Send + Sync + 'static> UnifiedPlanExecutor<'_, '_, S> {
    pub(super) fn execute_explain(
        &self,
        body: &UnifiedPlan,
        options: &uqa_sql::explain::ExplainOptions,
        unbound_parameters: Option<&[uqa_sql::SQLParam]>,
    ) -> Result<SQLResult, SQLError> {
        let settings = options.interpret()?;
        let planning = Planning {
            scope: self.context.diagnostics.diagnostics_scope(
                None,
                uqa_core::io_usage::IOOptions {
                    buffers: settings.buffers,
                    wal: false,
                },
            )?,
            started: std::time::Instant::now(),
        };
        if let Some(parameters) = unbound_parameters {
            let mut executor = UnifiedPlanExecutor::new_nested(self.context.clone(), parameters);
            executor
                .privilege_subject
                .clone_from(&self.privilege_subject);
            executor.explain_statement(body, &settings, planning)
        } else {
            self.explain_statement(body, &settings, planning)
        }
    }

    /// EXPLAIN plans a query and optionally runs it with a relation destination; utility statements themselves are not ordinary nested execution.
    fn explain_statement(
        &self,
        body: &UnifiedPlan,
        settings: &ExplainSettings,
        planning: Planning,
    ) -> Result<SQLResult, SQLError> {
        let destination;
        let query = match body {
            UnifiedPlan::Query(_) => {
                destination = None;
                body.into()
            }
            UnifiedPlan::Command(command) => match command.as_ref() {
                CommandPlan::Insert(_)
                | CommandPlan::Update(_)
                | CommandPlan::Delete(_)
                | CommandPlan::Merge(_) => {
                    destination = None;
                    body.into()
                }
                CommandPlan::DeclareCursor { query, .. } => {
                    destination = None;
                    uqa_sql::plan::PlanRef::Query(query)
                }
                CommandPlan::CreateTableAs {
                    name,
                    if_not_exists,
                    persistence,
                    query,
                    ..
                } => {
                    if self.context.schemas.tables_as.explain_existing_target(
                        name,
                        *if_not_exists,
                        *persistence,
                    )? {
                        return self.explain_utility(body, settings, planning);
                    }
                    destination = Some(command.as_ref());
                    uqa_sql::plan::PlanRef::Query(query)
                }
                CommandPlan::CreateMaterializedView {
                    name,
                    if_not_exists,
                    query,
                    ..
                } => {
                    if self
                        .context
                        .schemas
                        .views
                        .explain_existing_target(name, *if_not_exists)?
                    {
                        return self.explain_utility(body, settings, planning);
                    }
                    destination = Some(command.as_ref());
                    uqa_sql::plan::PlanRef::Query(query)
                }
                CommandPlan::Execute { name, params } => {
                    let bound = crate::query::prepared::bind_execute_parameters(
                        self.context.prepared.arguments,
                        name,
                        self.context.prepared.state.prepared_parameter_types(name),
                        params,
                    )?;
                    let plan = self
                        .context
                        .prepared
                        .plans
                        .plan_for_execution(name, &bound)?
                        .ok_or_else(|| {
                            uqa_sql::prepared::statement_error("26000", name, "does not exist")
                        })?;
                    let mut executor =
                        UnifiedPlanExecutor::new_nested(self.context.clone(), &bound);
                    executor
                        .privilege_subject
                        .clone_from(&self.privilege_subject);
                    return executor.explain_selected_statement(&plan, settings, planning);
                }
                _ => return self.explain_utility(body, settings, planning),
            },
        };
        self.explain_query(query, destination, settings, planning)
    }

    fn explain_query(
        &self,
        query: uqa_sql::plan::PlanRef<'_>,
        destination: Option<&CommandPlan>,
        settings: &ExplainSettings,
        planning: Planning,
    ) -> Result<SQLResult, SQLError> {
        let planned = self
            .context
            .physical_explain
            .plan_explained_statement(query)?;
        self.lock_explained_relations(&planned)?;
        let planned = match planned.into_query() {
            Ok(query) => {
                let ctes = self
                    .context
                    .queries
                    .statement_scope(self.privilege_subject.as_ref())?;
                crate::query::sources::prepared_queries::prepare_in_place(
                    &self.context.queries.query_context().source,
                    query,
                    self.params,
                    &ctes,
                )?
                .into_executable()
            }
            Err(command) => command,
        };
        self.explain_prepared_query(&planned, destination, settings, planning)
    }

    /// A prepared selector has already analyzed, optimized and costed its chosen executable. Borrow that immutable result; utility bodies still belong to their deferred preparation boundary.
    fn explain_selected_statement(
        &self,
        planned: &UnifiedPlan,
        settings: &ExplainSettings,
        planning: Planning,
    ) -> Result<SQLResult, SQLError> {
        if let UnifiedPlan::Command(command) = planned {
            if !matches!(
                command.as_ref(),
                CommandPlan::Insert(_)
                    | CommandPlan::Update(_)
                    | CommandPlan::Delete(_)
                    | CommandPlan::Merge(_)
            ) {
                return self.explain_statement(planned, settings, planning);
            }
        }
        self.lock_explained_relations(planned)?;
        if let UnifiedPlan::Query(query) = planned {
            let ctes = self
                .context
                .queries
                .statement_scope(self.privilege_subject.as_ref())?;
            if let crate::query::sources::prepared_queries::PreparedQuery::Owned(prepared) =
                crate::query::sources::prepared_queries::prepare(
                    &self.context.queries.query_context().source,
                    query,
                    self.params,
                    &ctes,
                )?
            {
                let prepared = prepared.into_executable();
                return self.explain_prepared_query(&prepared, None, settings, planning);
            }
        }
        self.explain_prepared_query(planned, None, settings, planning)
    }

    fn lock_explained_relations(&self, planned: &UnifiedPlan) -> Result<(), SQLError> {
        if self.context.validation.transactions.transaction_depth() != 0 {
            crate::query::locking::lock_explained_relations(
                self.context.queries.row_lock_context(),
                planned,
            )?;
        }
        Ok(())
    }

    fn explain_prepared_query(
        &self,
        body: &UnifiedPlan,
        destination: Option<&CommandPlan>,
        settings: &ExplainSettings,
        planning: Planning,
    ) -> Result<SQLResult, SQLError> {
        let mut query_scope = if let UnifiedPlan::Query(query) = body {
            let ctes = self
                .context
                .queries
                .statement_scope(self.privilege_subject.as_ref())?;
            crate::query::initialization::query(
                &self.context.queries.query_context().source,
                query,
                self.params,
                &ctes,
            )?;
            Some((query, ctes))
        } else {
            None
        };
        if let UnifiedPlan::Command(command) = body {
            crate::mutation::routine_calls::explain(
                &self.context.mutations.mutation_initialization_context(),
                self.context.mutations.mutation_context().targets,
                command,
                self.params,
            )?;
        }
        let retained = self.context.diagnostics.diagnostics_control()?;
        let control = uqa_core::memory::ProductionControl::new(
            retained.memory(),
            retained.cancellation(),
            self.context.runtime.cancellation,
        );
        let memory = settings
            .memory
            .then(|| body.planning_memory(&control))
            .transpose()?;
        let physical = self.context.physical_explain.physical_explain_plan(
            body,
            self.params,
            settings.costs,
            &control,
        )?;
        let shown = if settings.settings {
            self.context.validation.session.explain_settings(&control)?
        } else {
            control.finish(Vec::new(), control.empty_reservation())?
        };
        let (shown, shown_memory) = shown.into_parts();
        let (mut physical, physical_memory) = physical.into_parts();
        if let Some((query, scope)) = query_scope.as_mut() {
            crate::query::block::describe_access(
                &self.context.queries.query_context().source,
                query,
                self.params,
                scope,
                settings,
                &control,
                &mut physical,
            )?;
        }
        let estimates = if settings.costs {
            self.context.physical_explain.explained_plan_estimates(
                body,
                self.params,
                &mut physical,
                &control,
            )?
        } else {
            control.finish(Vec::new(), control.empty_reservation())?
        };
        physical.settings = shown;
        let (estimates, estimate_memory) = estimates.into_parts();
        physical.estimate = estimates.first().map(|node| node.estimate);
        physical.estimates = estimates;
        physical.planning_elapsed = Some(planning.started.elapsed());
        physical.planning = Some({
            let captured = planning.scope.finish_execution()?;
            uqa_sql::result::explain::ExplainPlanningMetrics {
                io: captured.io,
                io_timing: captured.io_timing,
                memory,
            }
        });
        let physical = control.finish(
            physical,
            control.combine(
                control.combine(physical_memory, shown_memory),
                estimate_memory,
            ),
        )?;
        let analysis = if settings.analyze {
            Some(self.analyze_explained(body, destination, settings, &retained, &physical)?)
        } else {
            None
        };
        self.render_explanation(body, settings, analysis.as_ref(), &physical)
    }

    fn analyze_explained(
        &self,
        body: &UnifiedPlan,
        destination: Option<&CommandPlan>,
        settings: &ExplainSettings,
        retained: &uqa_storage::read_control::StorageReadControl,
        physical: &uqa_sql::result::ExplainPhysicalPlan,
    ) -> Result<uqa_sql::result::ExplainAnalysis, SQLError> {
        let diagnostics = self.context.diagnostics.diagnostics_scope(
            Some(settings.timing),
            uqa_core::io_usage::IOOptions {
                buffers: settings.buffers,
                wal: settings.wal,
            },
        )?;
        let started = std::time::Instant::now();
        let mut measurement =
            crate::query::measurement::QueryMeasurement::new(settings.timing, retained.memory());
        let initializers = physical
            .scan
            .as_ref()
            .and_then(|scan| scan.initialization.as_ref());
        if let Some(inputs) = physical
            .join_inputs
            .as_ref()
            .filter(|_| destination.is_none())
        {
            measurement.track_join_inputs(inputs, &retained.production_control())?;
        }
        if let Some(scan) = physical.scan.as_ref().filter(|_| destination.is_none()) {
            measurement.input = Some(uqa_sql::result::explain::MeasuredInput::Direct);
            measurement.filter = crate::query::measurement::ScanObservation::for_scan(
                scan,
                &retained.production_control(),
            )?;
        }
        if let Some(inputs) = initializers.filter(|_| destination.is_none()) {
            let control = retained.production_control();
            let mut filters = uqa_core::memory::ProductionVec::new(control);
            filters.reserve(inputs.plans.len())?;
            for input in inputs.plans.iter() {
                let filter = match &input.scan {
                    Some(scan) => {
                        crate::query::measurement::ScanObservation::for_scan(scan, &control)?
                    }
                    None => None,
                };
                filters.push_produced(control.finish(filter, control.empty_reservation())?)?;
            }
            measurement.initializers = Some(crate::query::measurement::ScalarMeasurements {
                filters: filters.finish()?.into_shared(&control)?,
                slots: uqa_sql::result::explain::InitPlanMetrics::new(
                    inputs.plans.len(),
                    &retained.production_control(),
                )?,
                timing: settings.timing,
                memory: retained.memory().clone(),
            });
        }
        let mut executor = UnifiedPlanExecutor::new_nested(self.context.clone(), self.params);
        executor
            .privilege_subject
            .clone_from(&self.privilege_subject);
        let (affected_rows, serialization) = if let Some(destination) = destination {
            let _snapshot = crate::statement::validation::validate_plan(
                &self.context.validation,
                self.context.runtime.cancellation,
                body,
            )?;
            let result = executor.execute_explained_destination(destination, body, &measurement)?;
            (
                result.affected_rows,
                uqa_sql::result::explain::ExplainSerializationMetrics::default(),
            )
        } else {
            executor.consume_explained_output(body, settings, retained, &measurement)?
        };
        let diagnostics = diagnostics.finish_execution()?;
        Ok(uqa_sql::result::ExplainAnalysis {
            io: measurement.io(),
            io_timing: diagnostics.io_timing,
            vector_searches: diagnostics.vector_searches,
            join_metrics: measurement
                .join_metrics(&diagnostics.nodes, &retained.production_control())?,
            node_executions: diagnostics.nodes,
            elapsed: started.elapsed(),
            root: measurement.metrics(),
            initializers: measurement
                .initializers
                .map(|measurements| measurements.slots),
            affected_rows,
            serialization,
        })
    }

    fn consume_explained_output(
        &mut self,
        body: &UnifiedPlan,
        settings: &ExplainSettings,
        retained: &uqa_storage::read_control::StorageReadControl,
        measurement: &crate::query::measurement::QueryMeasurement,
    ) -> Result<(u64, uqa_sql::result::explain::ExplainSerializationMetrics), SQLError> {
        let serialization = if settings.serialize == uqa_sql::explain::ExplainSerialization::None {
            None
        } else {
            let scope = self
                .context
                .queries
                .statement_scope(self.privilege_subject.as_ref())?;
            let hook = self
                .context
                .queries
                .query_context()
                .source
                .relational
                .expression_scope(&scope)?;
            serialization::RowSerialization::new(
                settings.serialize,
                settings.timing,
                hook,
                retained,
                self.context.runtime.cancellation,
            )
        };
        let consumer = std::rc::Rc::new(
            consumer::ExplainConsumer::new(self.context.runtime.cancellation, measurement)
                .with_serialization(serialization),
        );
        let output = measurement.run(|| {
            self.execute_for_output_mode(
                body,
                super::QueryOutputMode::physical_consumer(consumer.clone()),
            )
        })?;
        match output {
            super::StatementOutput::Query(_) => Ok((0, consumer.serialization())),
            super::StatementOutput::Mutation(output) => {
                let affected_rows = output.affected_rows;
                Ok((affected_rows, consumer.serialization()))
            }
            super::StatementOutput::Command(_) => Err(SQLError::Internal(
                "EXPLAIN query execution returned a utility result".into(),
            )),
        }
    }

    fn explain_utility(
        &self,
        body: &UnifiedPlan,
        settings: &ExplainSettings,
        planning: Planning,
    ) -> Result<SQLResult, SQLError> {
        drop(planning);
        self.render_explanation(
            body,
            settings,
            None,
            &uqa_sql::result::ExplainPhysicalPlan::default(),
        )
    }

    fn render_explanation(
        &self,
        body: &UnifiedPlan,
        settings: &ExplainSettings,
        analysis: Option<&uqa_sql::result::ExplainAnalysis>,
        physical: &uqa_sql::result::ExplainPhysicalPlan,
    ) -> Result<SQLResult, SQLError> {
        let retained = self.context.diagnostics.diagnostics_control()?;
        let control = uqa_core::memory::ProductionControl::new(
            retained.memory(),
            retained.cancellation(),
            self.context.runtime.cancellation,
        );
        (self.context.explain)(body, settings, analysis, physical, &control)
    }

    fn execute_explained_destination(
        &self,
        destination: &CommandPlan,
        source: &UnifiedPlan,
        measurement: &crate::query::measurement::QueryMeasurement,
    ) -> Result<SQLResult, SQLError> {
        let UnifiedPlan::Query(executable) = source else {
            return Err(SQLError::Internal(
                "explained relation destination requires a query".into(),
            ));
        };
        let explained = Some(crate::query::measurement::ExplainedQuery {
            plan: executable,
            measurement,
        });
        match destination {
            CommandPlan::CreateTableAs {
                name,
                placement,
                if_not_exists,
                column_names,
                with_no_data,
                persistence,
                on_commit,
                query,
                ..
            } => crate::schema::ctas::entry::run_create_table_as(
                self.context.schemas.tables_as,
                crate::schema::ctas::CreateTableAsExecution {
                    name,
                    placement,
                    if_not_exists: *if_not_exists,
                    column_names,
                    with_no_data: *with_no_data,
                    persistence: *persistence,
                    on_commit: *on_commit,
                    query,
                    explained,
                    params: self.params,
                },
            ),
            CommandPlan::CreateMaterializedView {
                name,
                column_names,
                if_not_exists,
                with_no_data,
                placement,
                options,
                query,
            } => {
                let rows = crate::schema::view_creation::register_materialized_view_plan(
                    self.context.schemas.views,
                    crate::schema::view_creation::MaterializedViewRegistration {
                        name,
                        placement,
                        column_names,
                        plan: query.try_clone()?,
                        explained,
                        if_not_exists: *if_not_exists,
                        with_no_data: *with_no_data,
                        options,
                        params: self.params,
                    },
                )?;
                Ok(SQLResult::from_affected(rows.unwrap_or(0)))
            }
            _ => Err(SQLError::Internal(
                "invalid explained relation destination".into(),
            )),
        }
    }
}
