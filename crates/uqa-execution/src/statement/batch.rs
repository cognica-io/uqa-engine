//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL batch scheduling over live cache, transaction and statement inputs.

use super::{
    plan_executor::{StatementOutput, UnifiedPlanExecutor},
    transactions::{
        abort_explicit_statement_error, rollback_after_statement_error, rollback_implicit_statement,
    },
};
use crate::query::locking::query_has_row_locks_with_control;
use context::{BatchExecutionContext, CachedStatement};
use std::sync::Arc;
use uqa_sql::{
    plan::UnifiedPlan,
    semantics::effects::{
        is_transaction_control, query_may_mutate_engine, query_requires_statement_transaction,
        transaction_blocks::{no_active_transaction_error, transaction_requires_explicit_block},
    },
    SQLError, SQLParam, SQLResult,
};

pub(super) mod analysis;
pub mod context;

#[cfg(test)]
mod tests;

pub fn execute<S: Clone + Send + Sync + 'static>(
    context: &BatchExecutionContext<'_, S>,
    sql: &str,
    params: &[SQLParam],
) -> Result<SQLResult, SQLError> {
    execute_with_context(context, sql, params, false, &mut None)
}

/// Execute native syntax through the same snapshot, deadline and transaction scheduler as SQL text, without reading or publishing text-cache entries.
pub fn execute_prepared_statement<S: Clone + Send + Sync + 'static>(
    context: &BatchExecutionContext<'_, S>,
    statement: Arc<uqa_sql::Statement>,
    name: &str,
    sql: Option<&str>,
    params: &[SQLParam],
    nested_statement: bool,
) -> Result<SQLResult, SQLError> {
    context
        .runtime
        .cancellation
        .check()
        .map_err(|error| abort_explicit_statement_error(context.transactions, error.into()))?;
    context.transactions.refresh_idle_statement_view()?;
    let _statement_thread =
        super::context::statement_thread_scope(context.statements, context.runtime.cancellation);
    let display = context
        .statements
        .diagnostic_search_path()
        .map(|path| uqa_sql::ast::TypeDisplayScope::enter(&path));

    execute_uncached_or_snapshot_scoped(
        context,
        StatementSource {
            sql,
            prepared: Some(name),
            syntax: Some(&statement),
        },
        params,
        nested_statement,
        &mut None,
        display.as_ref(),
        None,
    )
}

pub fn execute_nested<S: Clone + Send + Sync + 'static>(
    context: &BatchExecutionContext<'_, S>,
    sql: &str,
    params: &[SQLParam],
) -> Result<SQLResult, SQLError> {
    execute_with_context(context, sql, params, true, &mut None)
}

/// Receives a simple Query message in statement order. COPY uses a separate
/// byte stream while its transaction segment is still open.
pub trait ClientQueryReceiver {
    fn result(&mut self, result: &SQLResult) -> Result<(), SQLError>;
    fn copy(&mut self, statement: &uqa_sql::copy::CopyStatement) -> Result<u64, SQLError>;
}

impl ClientQueryReceiver for &mut dyn FnMut(&SQLResult) -> Result<(), SQLError> {
    fn result(&mut self, result: &SQLResult) -> Result<(), SQLError> {
        self(result)
    }
    fn copy(&mut self, _: &uqa_sql::copy::CopyStatement) -> Result<u64, SQLError> {
        Err(uqa_sql::copy::stream_required())
    }
}

enum ResultConsumer<'a> {
    Completed(&'a mut dyn ClientQueryReceiver),
    Rows(&'a mut dyn FnMut(&SQLResult) -> Result<(), SQLError>),
    WithinStatement(&'a mut dyn FnMut(StatementOutput) -> Result<(), SQLError>),
}

/// Consume results before the implicit statement or batch commits. Consumer errors
/// follow the same rollback/abort path as errors raised by statement execution.
pub fn execute_with_output<S: Clone + Send + Sync + 'static>(
    context: &BatchExecutionContext<'_, S>,
    sql: &str,
    params: &[SQLParam],
    consume: &mut dyn FnMut(StatementOutput) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    execute_with_context(
        context,
        sql,
        params,
        false,
        &mut Some(ResultConsumer::WithinStatement(consume)),
    )
    .map(|_| ())
}

fn execute_plan<S: Clone + Send + Sync + 'static>(
    executor: &mut UnifiedPlanExecutor<'_, '_, S>,
    plan: &UnifiedPlan,
    consumer: &mut Option<ResultConsumer<'_>>,
    prepared: Option<&str>,
) -> Result<SQLResult, SQLError> {
    let result = if let Some(name) = prepared {
        executor.execute_host_prepared(name)?
    } else if let Some(ResultConsumer::WithinStatement(consume)) = consumer {
        consume(executor.execute_for_output(plan)?.into_client_output()?)?;
        // This entry point hands off the result and returns no public row vector.
        return Ok(SQLResult::empty());
    } else {
        executor.execute(plan)?
    };
    result.into_client_result()
}

enum StatementInput<'sql> {
    Cached(Arc<uqa_sql::Statement>),
    Parsed(uqa_sql::ParsedStatement<'sql>),
}

impl StatementInput<'_> {
    fn is_notification_listener_command(&self) -> bool {
        match self {
            Self::Cached(statement) => matches!(
                statement.as_ref(),
                uqa_sql::Statement::Listen { .. } | uqa_sql::Statement::Unlisten { .. }
            ),
            Self::Parsed(statement) => statement.is_notification_listener_command(),
        }
    }
}

pub fn execute_simple_query<S: Clone + Send + Sync + 'static>(
    context: &BatchExecutionContext<'_, S>,
    sql: &str,
    params: &[SQLParam],
    nested_statement: bool,
    consume: &mut dyn FnMut(&SQLResult) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    execute_message(
        context,
        sql,
        params,
        nested_statement,
        ResultConsumer::Rows(consume),
    )
}

pub fn execute_client_query<S: Clone + Send + Sync + 'static>(
    context: &BatchExecutionContext<'_, S>,
    sql: &str,
    params: &[SQLParam],
    nested_statement: bool,
    consume: &mut dyn ClientQueryReceiver,
) -> Result<(), SQLError> {
    execute_message(
        context,
        sql,
        params,
        nested_statement,
        ResultConsumer::Completed(consume),
    )
}

fn execute_message<S: Clone + Send + Sync + 'static>(
    context: &BatchExecutionContext<'_, S>,
    sql: &str,
    params: &[SQLParam],
    nested_statement: bool,
    receiver: ResultConsumer<'_>,
) -> Result<(), SQLError> {
    let mut consumer = Some(receiver);
    let result = execute_with_context(context, sql, params, nested_statement, &mut consumer)?;
    consume_result(context, &result, &mut consumer)
}

fn consume_result<S: Clone + Send + Sync + 'static>(
    context: &BatchExecutionContext<'_, S>,
    result: &SQLResult,
    consumer: &mut Option<ResultConsumer<'_>>,
) -> Result<(), SQLError> {
    let consume: &mut dyn ClientQueryReceiver = match consumer {
        Some(ResultConsumer::Completed(client)) => *client,
        Some(ResultConsumer::Rows(rows)) => rows,
        _ => return Ok(()),
    };
    let _statement_thread =
        super::context::statement_thread_scope(context.statements, context.runtime.cancellation);
    consume
        .result(result)
        .map_err(|error| abort_explicit_statement_error(context.transactions, error))?;
    Ok(())
}

pub(super) fn permits_implicit_read<S: Clone + Send + Sync + 'static>(
    context: &BatchExecutionContext<'_, S>,
    plan: &uqa_sql::plan::UnifiedPlan,
) -> Result<bool, SQLError> {
    match plan {
        uqa_sql::plan::UnifiedPlan::Query(query) => Ok(!query_requires_statement_transaction(
            &context.effects.query_effect_context(),
            query,
        )?),
        uqa_sql::plan::UnifiedPlan::Command(_) => Ok(false),
    }
}

fn execute_with_context<S: Clone + Send + Sync + 'static>(
    context: &BatchExecutionContext<'_, S>,
    sql: &str,
    params: &[SQLParam],
    nested_statement: bool,
    consumer: &mut Option<ResultConsumer<'_>>,
) -> Result<SQLResult, SQLError> {
    // Reject cancelled tokens up-front so a stale cancel signal does
    // not leak into a fresh batch. Callers that want the
    // cancellation flag preserved across statements should use
    // their session cancellation-reset API explicitly between calls.
    if let Err(error) = context.runtime.cancellation.check() {
        return Err(abort_explicit_statement_error(
            context.transactions,
            error.into(),
        ));
    }
    context.transactions.refresh_idle_statement_view()?;
    let _statement_thread =
        super::context::statement_thread_scope(context.statements, context.runtime.cancellation);
    // Diagnostics spell user-defined types as the statement's search path finds them.
    let display = context
        .statements
        .diagnostic_search_path()
        .map(|path| uqa_sql::ast::TypeDisplayScope::enter(&path));
    let cached = context.cache.cached_sql_statement(sql);
    if !context.persistent_backend && context.transactions.transaction_depth() == 0 {
        if let Some((plan, parser)) = cached.as_ref().and_then(|cached| {
            cached
                .optimized_plan_for(params)
                .map(|plan| (plan, &cached.parser))
        }) {
            let _statement_deadline = (!nested_statement)
                .then(|| context::statement_deadline(context))
                .flatten();
            if permits_implicit_read(context, plan.as_ref())? {
                for notice in parser.notices.iter() {
                    context.runtime.notices.push(notice.clone());
                }
                let mut executor = UnifiedPlanExecutor::with_nested_statement(
                    context.statements.statement_execution_context(),
                    params,
                    nested_statement,
                )
                .with_source_sql(sql);
                return context::with_implicit_read(context.transactions, || {
                    execute_plan(&mut executor, plan.as_ref(), consumer, None)
                });
            }
        }
    }
    execute_uncached_or_snapshot_scoped(
        context,
        StatementSource {
            sql: Some(sql),
            prepared: None,
            syntax: None,
        },
        params,
        nested_statement,
        consumer,
        display.as_ref(),
        cached,
    )
}

#[derive(Clone, Copy)]
struct StatementSource<'a> {
    sql: Option<&'a str>,
    prepared: Option<&'a str>,
    syntax: Option<&'a Arc<uqa_sql::Statement>>,
}

#[inline(never)]
#[expect(
    clippy::too_many_lines,
    reason = "preserves statement transaction order"
)]
fn execute_uncached_or_snapshot_scoped<S: Clone + Send + Sync + 'static>(
    context: &BatchExecutionContext<'_, S>,
    source: StatementSource<'_>,
    params: &[SQLParam],
    nested_statement: bool,
    consumer: &mut Option<ResultConsumer<'_>>,
    display: Option<&uqa_sql::ast::TypeDisplayScope>,
    cached_statement: Option<CachedStatement>,
) -> Result<SQLResult, SQLError> {
    let source_sql = source.sql;
    let sql = source_sql.unwrap_or_default();
    // Parse an uncached batch completely before executing its first statement.
    // This preserves syntax atomicity. Exact single-statement cache hits reuse
    // the parsed AST and logical plan; batches still lower each statement only
    // when its turn arrives so earlier DDL, SET, ANALYZE, and function commands
    // can affect the following statement's semantics.
    let (mut statements, mut cached_entry, parser) = match cached_statement {
        Some(cached) => {
            let parser = cached.parser.clone();
            for notice in parser.notices.iter() {
                context.runtime.notices.push(notice.clone());
            }
            (
                vec![StatementInput::Cached(cached.statement.clone())],
                Some(cached),
                parser,
            )
        }
        None if source.syntax.is_some() => (
            vec![StatementInput::Cached(Arc::clone(
                source.syntax.expect("prepared statement syntax"),
            ))],
            None,
            uqa_sql::parser::ParserMetadata::default(),
        ),
        None => {
            let (statements, parser) =
                uqa_sql::parser::with_settings(context.statements.parser_settings(), || {
                    uqa_sql::parse_statements(sql)
                });
            for notice in parser.notices.iter() {
                context.runtime.notices.push(notice.clone());
            }
            let statements = statements
                .map_err(|error| abort_explicit_statement_error(context.transactions, error))?;
            (
                statements.into_iter().map(StatementInput::Parsed).collect(),
                None,
                parser,
            )
        }
    };
    if context.statements.notification_subscriptions_required() {
        for statement in &statements {
            context.runtime.cancellation.check().map_err(|error| {
                abort_explicit_statement_error(context.transactions, error.into())
            })?;
            if statement.is_notification_listener_command() {
                return Err(abort_explicit_statement_error(
                    context.transactions,
                    SQLError::NotificationRequiresSubscription,
                ));
            }
        }
    }
    let empty_request = statements.is_empty();
    if empty_request {
        if params.is_empty() {
            return Ok(SQLResult::empty());
        }
        // An empty request still binds supplied inputs in the native operation scope.
        statements.push(StatementInput::Cached(Arc::new(uqa_sql::Statement::Empty)));
    }
    let is_single_statement = statements.len() == 1;
    let cache_single_statement =
        is_single_statement && !empty_request && source_sql.is_some() && source.prepared.is_none();
    let final_statement_index = statements.len() - 1;
    let simple_query_batch = !is_single_statement;
    let begin_segment = |open: &mut bool| -> Result<(), SQLError> {
        if simple_query_batch && !*open && context.transactions.transaction_depth() == 0 {
            context.transactions.begin_simple_query_transaction()?;
            *open = true;
        }
        Ok(())
    };
    let mut implicit_segment_open = false;
    let execution = (|| -> Result<SQLResult, SQLError> {
        let mut last = SQLResult::empty();
        for (statement_index, statement) in statements.into_iter().enumerate() {
            let _statement_deadline = (!nested_statement)
                .then(|| context::statement_deadline(context))
                .flatten();
            if let Err(error) = context.runtime.cancellation.check() {
                return Err(abort_explicit_statement_error(
                    context.transactions,
                    error.into(),
                ));
            }
            // An earlier command can have completed or chained the transaction while the message clock stays fixed.
            let _statement_thread = super::context::statement_thread_scope(
                context.statements,
                context.runtime.cancellation,
            );
            // An earlier statement of the message may have changed the search path.
            if let (Some(display), Some(path)) = (
                display.filter(|_| statement_index > 0),
                context.statements.diagnostic_search_path(),
            ) {
                display.refresh(&path);
            }
            let (parsed_statement, batch_statement) = match statement {
                StatementInput::Cached(statement) => (Some(statement), None),
                StatementInput::Parsed(statement) => {
                    if let Some(copy) = statement.copy_statement().map_err(|error| {
                        abort_explicit_statement_error(context.transactions, error)
                    })? {
                        begin_segment(&mut implicit_segment_open)?;
                        let rows = match consumer {
                            Some(ResultConsumer::Completed(client)) => client.copy(&copy),
                            _ => crate::copy::without_stream(context.copy.as_ref(), &copy),
                        }
                        .map_err(|error| {
                            abort_explicit_statement_error(context.transactions, error)
                        })?;
                        last = SQLResult::empty();
                        last.command_tag = Some(format!("COPY {rows}"));
                        if statement_index != final_statement_index {
                            consume_result(context, &last, consumer)?;
                        }
                        continue;
                    }
                    let statement = statement.compile_for_binding().map_err(|error| {
                        abort_explicit_statement_error(context.transactions, error)
                    })?;
                    if is_single_statement {
                        (Some(Arc::new(statement)), None)
                    } else {
                        (None, Some(statement))
                    }
                }
            };
            let statement = parsed_statement
                .as_deref()
                .or(batch_statement.as_ref())
                .expect("compiled statement");
            let shared_statement =
                || Arc::clone(parsed_statement.as_ref().expect("single statement cache"));
            let transaction = match statement {
                uqa_sql::ast::Statement::Transaction(transaction) => Some(transaction.clone()),
                _ => None,
            };
            if simple_query_batch
                && transaction
                    .as_ref()
                    .is_some_and(transaction_requires_explicit_block)
                && (implicit_segment_open || context.transactions.transaction_depth() == 0)
            {
                return Err(no_active_transaction_error(
                    transaction.as_ref().expect("checked transaction command"),
                ));
            }
            if simple_query_batch
                && implicit_segment_open
                && transaction.as_ref().is_some_and(|transaction| {
                    matches!(
                        transaction,
                        uqa_sql::ast::TransactionStmt::Begin
                            | uqa_sql::ast::TransactionStmt::BeginWithCharacteristics(_)
                    )
                })
            {
                // PostgreSQL promotes the simple-query message's implicit
                // transaction to an explicit block. The preceding statements
                // stay uncommitted; a later COMMIT or ROLLBACK controls them.
                context.transactions.promote_simple_query_transaction()?;
                if let Some(uqa_sql::ast::TransactionStmt::BeginWithCharacteristics(options)) =
                    transaction
                {
                    context.transactions.run_transaction_statement(
                        uqa_sql::ast::TransactionStmt::SetCharacteristics(options),
                    )?;
                }
                implicit_segment_open = false;
                last = SQLResult::empty();
                last.command_tag = Some("BEGIN".into());
                if statement_index != final_statement_index {
                    consume_result(context, &last, consumer)?;
                }
                continue;
            }
            if transaction.is_none() {
                begin_segment(&mut implicit_segment_open)?;
            }
            if transaction.is_none() && context.transactions.transaction_depth() != 0 {
                let mut row_lock_statement = None;
                let result = context::with_active_transaction(context.transactions, || {
                    let planning_owner = context.planning.planning_control()?;
                    let control = planning_owner.control();
                    let initial_plan = analysis::lower(statement, context.aggregates, &control)?;
                    let empty_statement = matches!(initial_plan.as_ref(), UnifiedPlan::Command(command)
                        if matches!(command.as_ref(), uqa_sql::plan::CommandPlan::Empty));
                    let has_row_locks = matches!(initial_plan.as_ref(), UnifiedPlan::Query(query)
                        if query_has_row_locks_with_control(query, control)?);
                    let needs_row_lock_statement = has_row_locks
                        || matches!(initial_plan.as_ref(), UnifiedPlan::Command(_))
                            && !empty_statement;
                    row_lock_statement = needs_row_lock_statement
                        .then(|| context.row_locks.begin_row_lock_statement());
                    if has_row_locks {
                        context.row_locks.statement_row_lock_cache()?;
                    }
                    let _snapshot = if empty_statement {
                        None
                    } else {
                        context.transactions.prepare_explicit_statement_snapshot(
                            uqa_sql::semantics::effects::read_only::plan_sets_transaction_snapshot(
                                initial_plan.as_ref(),
                            ),
                        )?
                    };
                    drop(initial_plan);
                    // Earlier BEGIN or catalog changes precede this statement's admitted snapshot.
                    let mut plan = analysis::lower(statement, context.aggregates, &control)?;
                    if cache_single_statement {
                        context.cache.cache_sql_statement(
                            sql,
                            shared_statement(),
                            Some(plan.clone()),
                            parser.clone(),
                            &control,
                        )?;
                    }
                    let mutating_query = match plan.as_ref() {
                        uqa_sql::plan::UnifiedPlan::Query(query) => {
                            query_may_mutate_engine(&context.effects.query_effect_context(), query)
                        }
                        uqa_sql::plan::UnifiedPlan::Command(_) => Ok(false),
                    }?;
                    if mutating_query
                        && !has_row_locks
                        && context.transactions.prepare_explicit_transaction_writer()?
                    {
                        drop(plan);
                        plan = analysis::lower(statement, context.aggregates, &control)?;
                        if cache_single_statement {
                            context.cache.cache_sql_statement(
                                sql,
                                shared_statement(),
                                Some(plan.clone()),
                                parser.clone(),
                                &control,
                            )?;
                        }
                    }
                    let optimized = analysis::plan(
                        context,
                        sql,
                        plan,
                        params,
                        cache_single_statement && !nested_statement,
                        source.prepared.is_some(),
                        &control,
                    )?;
                    let mut executor = UnifiedPlanExecutor::with_nested_statement(
                        context.statements.statement_execution_context(),
                        params,
                        nested_statement || simple_query_batch,
                    )
                    .with_optional_source_sql(source_sql);
                    execute_plan(&mut executor, &optimized, consumer, source.prepared)
                });
                drop(row_lock_statement);
                last = result?;
                if statement_index != final_statement_index {
                    consume_result(context, &last, consumer)?;
                }
                continue;
            }

            let planning_owner = context
                .planning
                .planning_control()
                .map_err(|error| abort_explicit_statement_error(context.transactions, error))?;
            let control = planning_owner.control();
            let cache_initial_statement = cache_single_statement && cached_entry.is_none();
            let (initial_plan, cached_optimized_plan) = if is_single_statement {
                if let Some(cached) = cached_entry.take() {
                    let optimized = cached.optimized_plan_for(params).cloned();
                    (
                        match cached.logical_plan {
                            Some(plan) => plan,
                            None => analysis::lower(statement, context.aggregates, &control)
                                .map_err(|error| {
                                    abort_explicit_statement_error(context.transactions, error)
                                })?,
                        },
                        optimized,
                    )
                } else {
                    let plan = analysis::lower(statement, context.aggregates, &control).map_err(
                        |error| abort_explicit_statement_error(context.transactions, error),
                    )?;
                    (plan, None)
                }
            } else {
                (
                    analysis::lower(statement, context.aggregates, &control).map_err(|error| {
                        abort_explicit_statement_error(context.transactions, error)
                    })?,
                    None,
                )
            };
            if is_transaction_control(initial_plan.as_ref()) {
                if cache_initial_statement {
                    context
                        .cache
                        .cache_sql_statement(
                            sql,
                            shared_statement(),
                            Some(initial_plan.clone()),
                            parser.clone(),
                            &control,
                        )
                        .map_err(|error| {
                            abort_explicit_statement_error(context.transactions, error)
                        })?;
                }
                let mut execute = || {
                    let analyzed = if source.prepared.is_none() && !params.is_empty() {
                        Some(context.planning.plan_owned_for_execution(
                            initial_plan.copy_for_rewrite(&control)?,
                            params,
                            &control,
                        )?)
                    } else {
                        None
                    };
                    // Completion follows host input binding. Prepared commands bind through their retained definition's request owner.
                    if source.prepared.is_none() {
                        if let Some(completed) = transaction.as_ref().and_then(|statement| {
                            super::transactions::complete_idle_transaction(
                                context.transactions,
                                context.runtime.notices,
                                statement,
                            )
                        }) {
                            return Ok(completed);
                        }
                    }
                    if simple_query_batch
                        && implicit_segment_open
                        && transaction
                            .as_ref()
                            .is_some_and(uqa_sql::ast::TransactionStmt::ends_segment)
                    {
                        context.runtime.notices.push(
                            uqa_sql::semantics::effects::transaction_blocks::no_transaction_in_progress_warning(),
                        );
                    }
                    let mut executor = UnifiedPlanExecutor::with_nested_statement(
                        context.statements.statement_execution_context(),
                        params,
                        nested_statement || simple_query_batch,
                    )
                    .with_optional_source_sql(source_sql);
                    execute_plan(
                        &mut executor,
                        analyzed.as_deref().unwrap_or(initial_plan.as_ref()),
                        consumer,
                        source.prepared,
                    )
                };
                last = if source.prepared.is_none()
                    && !params.is_empty()
                    && context.transactions.transaction_depth() != 0
                {
                    context::with_active_transaction(context.transactions, execute)?
                } else {
                    execute()?
                };
                if simple_query_batch
                    && transaction
                        .as_ref()
                        .is_some_and(uqa_sql::ast::TransactionStmt::ends_segment)
                {
                    implicit_segment_open = false;
                }
                if statement_index != final_statement_index {
                    consume_result(context, &last, consumer)?;
                }
                continue;
            }
            let empty_statement = matches!(
                initial_plan.as_ref(),
                UnifiedPlan::Command(command) if matches!(command.as_ref(), uqa_sql::plan::CommandPlan::Empty)
            );
            let (has_row_locks, needs_row_lock_statement) = match initial_plan.as_ref() {
                uqa_sql::plan::UnifiedPlan::Query(query) => {
                    let has_row_locks =
                        query_has_row_locks_with_control(query, control).map_err(|error| {
                            abort_explicit_statement_error(context.transactions, error)
                        })?;
                    (has_row_locks, has_row_locks)
                }
                uqa_sql::plan::UnifiedPlan::Command(_) => (false, !empty_statement),
            };
            let _row_lock_statement =
                needs_row_lock_statement.then(|| context.row_locks.begin_row_lock_statement());

            // Every persistent SQL statement owns one storage transaction when
            // the caller has not opened an explicit transaction. This is the
            // actual autocommit boundary: catalog, document, FTS, btree, vector,
            // graph, and registry writes either commit together or are all rolled
            // back. Memory commands use the same boundary so a fallible multi-row
            // mutation restores its pre-statement snapshot; read-only memory
            // queries avoid copying the whole database.
            let (is_read_query, requires_statement_transaction) = match initial_plan.as_ref() {
                uqa_sql::plan::UnifiedPlan::Query(query) => {
                    let mutates =
                        query_may_mutate_engine(&context.effects.query_effect_context(), query)?;
                    (
                        !mutates,
                        mutates
                            || query_requires_statement_transaction(
                                &context.effects.query_effect_context(),
                                query,
                            )?,
                    )
                }
                uqa_sql::plan::UnifiedPlan::Command(_) => (false, true),
            };
            let runs_outside_transaction = matches!(
                initial_plan.as_ref(),
                uqa_sql::plan::UnifiedPlan::Command(command)
                    if matches!(
                        command.as_ref(),
                        uqa_sql::plan::CommandPlan::Empty
                            | uqa_sql::plan::CommandPlan::Discard { .. }
                            | uqa_sql::plan::CommandPlan::Vacuum(_)
                            | uqa_sql::plan::CommandPlan::Cluster(_)
                            | uqa_sql::plan::CommandPlan::Reindex(_)
                    ) || matches!(command.as_ref(), uqa_sql::plan::CommandPlan::CreateIndex(index) if index.mode.concurrent())
            );
            let needs_implicit_transaction = !runs_outside_transaction
                && (context.needs_storage_read_snapshot()
                    || requires_statement_transaction
                    || has_row_locks);
            if needs_implicit_transaction {
                let sets_snapshot =
                    uqa_sql::semantics::effects::read_only::plan_sets_transaction_snapshot(
                        initial_plan.as_ref(),
                    );
                drop(initial_plan);
                if cache_initial_statement {
                    // Rollback retains parsed syntax without pinning a plan from before the statement snapshot.
                    context.cache.cache_sql_statement(
                        sql,
                        shared_statement(),
                        None,
                        parser.clone(),
                        &control,
                    )?;
                }
                if has_row_locks {
                    context.row_locks.statement_row_lock_cache()?;
                }
                context
                    .transactions
                    .begin_implicit_statement_transaction(is_read_query)?;
                let mut snapshot = context
                    .transactions
                    .prepare_explicit_statement_snapshot(sets_snapshot)
                    .or_else(|error| rollback_after_statement_error(context.transactions, error))?;
                // Catalog/table refresh intentionally invalidates cached logical
                // plans even when the in-process generation did not move: a
                // sibling SQLite writer can release its lock immediately before
                // publishing that generation. Re-lower the parsed statement while
                // the database snapshot is pinned, then optimize that exact plan.
                let mut plan = analysis::lower(statement, context.aggregates, &control)
                    .or_else(|error| rollback_after_statement_error(context.transactions, error))?;
                if cache_single_statement {
                    context
                        .cache
                        .cache_sql_statement(
                            sql,
                            shared_statement(),
                            Some(plan.clone()),
                            parser.clone(),
                            &control,
                        )
                        .or_else(|error| {
                            rollback_after_statement_error(context.transactions, error)
                        })?;
                }
                let must_restart_as_writer =
                    if is_read_query && context.persistent_backend && !has_row_locks {
                        match plan.as_ref() {
                            uqa_sql::plan::UnifiedPlan::Query(query) => {
                                match query_may_mutate_engine(
                                    &context.effects.query_effect_context(),
                                    query,
                                ) {
                                    Ok(mutates) => mutates,
                                    Err(error) => {
                                        return rollback_after_statement_error(
                                            context.transactions,
                                            error,
                                        )
                                    }
                                }
                            }
                            uqa_sql::plan::UnifiedPlan::Command(_) => false,
                        }
                    } else {
                        false
                    };
                if must_restart_as_writer {
                    drop(snapshot);
                    rollback_implicit_statement(
                        context.transactions,
                        "restart read transaction as writer",
                    )?;
                    context
                        .transactions
                        .begin_implicit_statement_transaction(false)?;
                    snapshot = context
                        .transactions
                        .prepare_explicit_statement_snapshot(sets_snapshot)
                        .or_else(|error| {
                            rollback_after_statement_error(context.transactions, error)
                        })?;
                    drop(plan);
                    plan = analysis::lower(statement, context.aggregates, &control).or_else(
                        |error| rollback_after_statement_error(context.transactions, error),
                    )?;
                    if cache_single_statement {
                        context
                            .cache
                            .cache_sql_statement(
                                sql,
                                shared_statement(),
                                Some(plan.clone()),
                                parser.clone(),
                                &control,
                            )
                            .or_else(|error| {
                                rollback_after_statement_error(context.transactions, error)
                            })?;
                    }
                }
                let mutating_query = match plan.as_ref() {
                    uqa_sql::plan::UnifiedPlan::Query(query) => {
                        query_may_mutate_engine(&context.effects.query_effect_context(), query)
                    }
                    uqa_sql::plan::UnifiedPlan::Command(_) => Ok(false),
                };
                let mutating_query = match mutating_query {
                    Ok(mutates) => mutates,
                    Err(error) => {
                        return rollback_after_statement_error(context.transactions, error)
                    }
                };
                if mutating_query && context.persistent_backend && !has_row_locks {
                    match context.transactions.prepare_explicit_transaction_writer() {
                        Ok(true) => {
                            drop(plan);
                            plan = analysis::lower(statement, context.aggregates, &control)
                                .or_else(|error| {
                                    rollback_after_statement_error(context.transactions, error)
                                })?;
                            if cache_single_statement {
                                context
                                    .cache
                                    .cache_sql_statement(
                                        sql,
                                        shared_statement(),
                                        Some(plan.clone()),
                                        parser.clone(),
                                        &control,
                                    )
                                    .or_else(|error| {
                                        rollback_after_statement_error(context.transactions, error)
                                    })?;
                            }
                        }
                        Ok(false) => {}
                        Err(error) => {
                            return rollback_after_statement_error(context.transactions, error)
                        }
                    }
                }
                let optimized = match analysis::plan(
                    context,
                    sql,
                    plan,
                    params,
                    cache_single_statement && !nested_statement,
                    source.prepared.is_some(),
                    &control,
                ) {
                    Ok(plan) => plan,
                    Err(error) => {
                        return rollback_after_statement_error(context.transactions, error)
                    }
                };
                let mut executor = UnifiedPlanExecutor::with_nested_statement(
                    context.statements.statement_execution_context(),
                    params,
                    nested_statement || simple_query_batch,
                )
                .with_optional_source_sql(source_sql);
                let executed = execute_plan(&mut executor, &optimized, consumer, source.prepared);
                drop(snapshot);
                match executed {
                    Ok(result) => {
                        // Commit failure cleanup is owned by the transaction
                        // layer, including cache restoration and stack reset.
                        context
                            .transactions
                            .run_transaction_statement(uqa_sql::ast::TransactionStmt::Commit)?;
                        last = result;
                    }
                    Err(statement_error) => {
                        return rollback_after_statement_error(
                            context.transactions,
                            statement_error,
                        )
                    }
                }
            } else {
                if cache_initial_statement {
                    context
                        .cache
                        .cache_sql_statement(
                            sql,
                            shared_statement(),
                            Some(initial_plan.clone()),
                            parser.clone(),
                            &control,
                        )
                        .map_err(|error| {
                            abort_explicit_statement_error(context.transactions, error)
                        })?;
                }
                // The memory planner can reuse its cached plan before opening the read frame.
                let optimized = if source.prepared.is_some() {
                    initial_plan.clone()
                } else if let Some(plan) = cached_optimized_plan {
                    plan
                } else {
                    let (plan, reusable) = context.planning.plan_owned_for_statement_cache(
                        initial_plan.copy_for_rewrite(&control)?,
                        params,
                        &control,
                    )?;

                    if cache_single_statement && reusable {
                        context
                            .cache
                            .cache_optimized_sql_plan(sql, plan.clone(), &control)?;
                    }
                    plan
                };
                let mut executor = UnifiedPlanExecutor::with_nested_statement(
                    context.statements.statement_execution_context(),
                    params,
                    nested_statement || simple_query_batch,
                )
                .with_optional_source_sql(source_sql);
                let mut execute =
                    || execute_plan(&mut executor, optimized.as_ref(), consumer, source.prepared);
                last = if runs_outside_transaction {
                    execute()?
                } else {
                    context::with_implicit_read(context.transactions, execute)?
                };
            }
            if statement_index != final_statement_index {
                consume_result(context, &last, consumer)?;
            }
        }
        Ok(last)
    })();
    if !simple_query_batch {
        return execution;
    }
    let _statement_thread =
        super::context::statement_thread_scope(context.statements, context.runtime.cancellation);
    match execution {
        Ok(result) if implicit_segment_open => {
            context
                .transactions
                .run_transaction_statement(uqa_sql::ast::TransactionStmt::Commit)?;
            Ok(result)
        }
        Ok(result) => Ok(result),
        Err(error) if implicit_segment_open && context.transactions.transaction_depth() != 0 => {
            rollback_after_statement_error(context.transactions, error)
        }
        Err(error) => Err(error),
    }
}
