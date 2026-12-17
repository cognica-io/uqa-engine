//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::Engine;
use crate::transactions::prepared::PreparedOperation;
use std::sync::{Arc, Weak};
use uqa_sql::copy::ClientStatement;
use uqa_sql::{ColumnType, RowSchema, SQLError, SQLParam, SQLResult};

/// A session-owned prepared definition's identity. Removing and recreating its catalog name never rebinds this handle.
pub struct PreparedStatement {
    name: String,
    source: Arc<uqa_sql::Statement>,
    owner: Weak<crate::state::SessionContext>,
    definition: Weak<()>,
}

/// Preparation-time parameter and positional result descriptors.
pub struct PreparedStatementDescription {
    pub parameter_types: Vec<Option<ColumnType>>,
    pub result_schema: Option<RowSchema>,
}

impl PreparedStatement {
    fn matches(&self, engine: &Engine, entry: &super::PreparedStatementPlan) -> bool {
        self.owner.ptr_eq(&Arc::downgrade(&engine.session))
            && self
                .definition
                .ptr_eq(&Arc::downgrade(&entry.definition_identity))
    }

    fn invalid(&self) -> SQLError {
        uqa_sql::prepared::statement_error("26000", &self.name, "does not exist")
    }
}

impl Engine {
    /// Prepare native SQL with optional explicit parameter declarations. Definitions survive transaction rollback and are removed by finalize, DEALLOCATE or DISCARD ALL.
    pub fn prepare_statement(
        &self,
        sql: &str,
        declared: &[ColumnType],
    ) -> Result<PreparedStatement, SQLError> {
        self.prepare_client_statement(sql, declared)?.into_sql()
    }

    /// Parse one protocol statement, retaining a validated stream command when
    /// the caller can carry COPY bytes outside the SQL message.
    pub fn prepare_client_statement(
        &self,
        sql: &str,
        declared: &[ColumnType],
    ) -> Result<ClientStatement<PreparedStatement>, SQLError> {
        self.with_prepared_registration(
            Some(sql),
            |engine| {
                uqa_execution::statement::prepared::parse_host_sql(
                    sql,
                    engine.parser_settings(),
                    &engine.runtime.notices,
                    &engine.runtime.cancellation,
                )
            },
            |engine, source| {
                let name = loop {
                    let identity = engine
                        .session
                        .next_prepared_handle
                        .fetch_update(
                            std::sync::atomic::Ordering::Relaxed,
                            std::sync::atomic::Ordering::Relaxed,
                            |value| value.checked_add(1),
                        )
                        .map_err(|_| SQLError::Routine {
                            sqlstate: "54000".into(),
                            message: "prepared statement identity space exhausted".into(),
                        })?;
                    let name = format!("__uqa_prepared_{identity}");
                    if !engine.session.prepared.read().contains_key(&name) {
                        break name;
                    }
                };
                uqa_execution::statement::prepared::register_host_statement(
                    &engine.prepared_registration_context(),
                    name.clone(),
                    &source,
                    sql,
                    declared,
                )?;
                let registry = engine.session.prepared.read();
                let entry = registry.get(&name).expect("published prepared definition");
                Ok(PreparedStatement {
                    name,
                    source,
                    owner: Arc::downgrade(&engine.session),
                    definition: Arc::downgrade(&entry.definition_identity),
                })
            },
        )
    }

    pub fn validate_prepared_statement(
        &self,
        statement: &PreparedStatement,
    ) -> Result<(), SQLError> {
        let _gate = self.lock_statement_gate();
        if self
            .session
            .prepared
            .read()
            .get(&statement.name)
            .is_some_and(|entry| statement.matches(self, entry))
        {
            Ok(())
        } else {
            Err(statement.invalid())
        }
    }

    pub fn describe_prepared_statement(
        &self,
        statement: &PreparedStatement,
    ) -> Result<PreparedStatementDescription, SQLError> {
        crate::queries::SQLExecutionScope::run(self, None, |nested| {
            self.run_prepared_operation(
                || {
                    let registry = self.session.prepared.read();
                    let entry = registry
                        .get(&statement.name)
                        .filter(|entry| statement.matches(self, entry))
                        .ok_or_else(|| statement.invalid())?;
                    Ok((
                        PreparedOperation::Describe {
                            returns_rows: entry.result_schema.is_some(),
                            outermost: !nested,
                            requires_analysis: uqa_sql::prepared::utility::requires_analysis(
                                &entry.source_plan,
                            ),
                        },
                        entry.clone(),
                    ))
                },
                |entry| {
                    if let Some(definition) =
                        uqa_planner::statement_planning::prepared::selection::describe_entry_with_control(
                            &self.prepared_definition_context(),
                            &entry,
                            &<Self as uqa_execution::routines::context::RoutineStatements>::planning_resources(self)?.control(),
                        )?
                    {
                        let mut registry = self.session.prepared.write();
                        let current = registry
                            .get_mut(&statement.name)
                            .filter(|current| statement.matches(self, current))
                            .ok_or_else(|| statement.invalid())?;
                        if current.logical_plan.ptr_eq(&entry.logical_plan) {
                            current.record_analysis(definition);
                        }
                    }
                    Ok(PreparedStatementDescription {
                        parameter_types: entry.parameter_types.to_vec(),
                        result_schema: entry.result_schema,
                    })
                },
            )
        })
    }

    pub fn execute_prepared_statement(
        &self,
        statement: &PreparedStatement,
        params: &[SQLParam],
    ) -> Result<SQLResult, SQLError> {
        self.with_prepared_binding(
            statement,
            params.len(),
            |entry| entry.source_sql.clone(),
            |sql| {
                let text = sql.as_ref().map(|sql| sql.as_str());
                let (_execution, nested) = crate::queries::SQLExecutionScope::enter(self, text);
                uqa_execution::statement::batch::execute_prepared_statement(
                    &self.batch_execution_context(),
                    Arc::clone(&statement.source),
                    &statement.name,
                    text,
                    params,
                    nested,
                )
            },
        )
    }

    /// Admit client parameter conversion only after validating the prepared identity,
    /// parameter count and transaction state. Input hooks run in the statement context.
    pub fn bind_prepared_input<T>(
        &self,
        statement: &PreparedStatement,
        parameter_count: usize,
        produce: impl FnOnce(
            &[Option<ColumnType>],
            &uqa_core::memory::ProductionControl<'_>,
        ) -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        self.with_prepared_binding(
            statement,
            parameter_count,
            |entry| entry.parameter_types.clone(),
            |types| {
                let _thread = self.statement_thread_context().enter();
                let resources =
                <Self as uqa_execution::routines::context::RoutineStatements>::planning_resources(
                    self,
                )?;
                produce(&types, &resources.control())
            },
        )
    }

    fn with_prepared_binding<I, T>(
        &self,
        statement: &PreparedStatement,
        parameter_count: usize,
        retain: impl FnOnce(&super::PreparedStatementPlan) -> I,
        run: impl FnOnce(I) -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        crate::queries::SQLExecutionScope::command(self, || {
            self.run_prepared_operation(
                || {
                    let registry = self.session.prepared.read();
                    let entry = registry
                        .get(&statement.name)
                        .filter(|entry| statement.matches(self, entry))
                        .ok_or_else(|| statement.invalid())?;
                    uqa_sql::prepared::validate_host_parameter_count(
                        &statement.name,
                        parameter_count,
                        entry.parameter_types.len(),
                    )?;
                    Ok((
                        PreparedOperation::Bind {
                            statement: Arc::clone(&statement.source),
                            parameter_count,
                        },
                        retain(entry),
                    ))
                },
                run,
            )
        })
    }

    /// An invalidated handle is harmless to release and cannot remove a replacement definition.
    pub fn finalize_prepared_statement(&self, statement: &PreparedStatement) {
        let _gate = self.lock_statement_gate();
        let mut registry = self.session.prepared.write();
        if registry
            .get(&statement.name)
            .is_some_and(|entry| statement.matches(self, entry))
        {
            registry.remove(&statement.name);
        }
    }

    pub fn register_prepared(
        &self,
        name: String,
        definition: uqa_sql::ast::Statement,
    ) -> Result<(), uqa_sql::SQLError> {
        self.with_prepared_registration(
            None,
            |_| Ok(ClientStatement::SQL(Arc::new(definition))),
            |engine, definition| {
                uqa_execution::statement::prepared::register_statement(
                    &engine.prepared_registration_context(),
                    name,
                    definition.as_ref().clone(),
                )
            },
        )?
        .into_sql()
    }

    pub(crate) fn prepared_parameter_types(
        &self,
        name: &str,
    ) -> Option<Vec<Option<uqa_sql::ast::ColumnType>>> {
        self.session
            .prepared
            .read()
            .get(name)
            .map(|entry| entry.parameter_types.to_vec())
    }

    /// Retain the current generic executable, or its analyzed input before planning, without copying the plan tree.
    pub fn lookup_prepared(&self, name: &str) -> Option<uqa_sql::plan::SharedExecutablePlan> {
        self.session.prepared.read().get(name).map(|entry| {
            entry
                .plan
                .clone()
                .unwrap_or_else(|| entry.logical_plan.clone())
        })
    }

    /// Invalidate executable plans without removing connection-owned definitions.
    /// Catalog changes are checked when each statement is next executed, so a
    /// dropped dependency cannot make unrelated commands or rollback fail.
    pub(crate) fn invalidate_prepared_plans(&self) {
        uqa_execution::statement::prepared::invalidation::invalidate_execution_plans_with_routines(
            self.session.prepared.write().values_mut(),
            &self.session.routine_bodies,
        );
    }

    /// Read original input syntax again after a binding dependency changes.
    pub(crate) fn invalidate_prepared_analysis(&self) {
        uqa_execution::statement::prepared::invalidation::PreparedCatalogChange::GlobalCatalog
            .invalidate_with_routines(
                self.session.prepared.write().values_mut(),
                &self.session.routine_bodies,
            );
    }

    pub fn deallocate_prepared(&self, name: Option<&str>) {
        let _gate = self.lock_statement_gate();
        match name {
            Some(name) => {
                self.session.prepared.write().remove(name);
            }
            None => self.session.prepared.write().clear(),
        }
    }
}
