//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lazy table-function evaluation, host callback streams, cancellation, and ordinality.

use super::{
    context::TableFunctionContext, dispatch::build_table_function_rows_with_row,
    returned_table_function_rows, returned_table_function_stream, values::string_to_table_values,
    ResultColumns, RetainedTableFunctionRows, TableFunctionCall, TableFunctionRows,
};
use crate::scalar::plan::PlanSubqueryArena;
use crate::{ScalarEvalContext, ScalarExpr};
use uqa_core::memory::{Produced, ProductionControl};
use uqa_core::Value;
use uqa_sql::catalog::builtin_routines::{JSONFunction, SeriesFunction, UnnestFunction};
use uqa_sql::catalog::extensions::ModelReport;
use uqa_sql::catalog::record_function::CatalogRecord;
use uqa_sql::SQLError;

/// Build a table-function result as a fallible owned row stream. Built-in cardinality-producing functions are evaluated lazily; registered/user functions keep their existing vector-valued API and are adapted at this explicit extension boundary. A correlated lateral caller supplies its physical outer row so function arguments are evaluated in the same scope used during binding.
#[allow(clippy::similar_names)]
pub fn build_table_function_row_stream_with_row(
    context: &TableFunctionContext<'_>,
    call: TableFunctionCall<'_>,
    row: Option<&crate::OwnedPhysicalRow>,
) -> Result<TableFunctionRows, SQLError> {
    build_table_function_row_stream_with_control(
        context,
        call,
        row,
        &ProductionControl::uncontrolled(),
    )
    .map(RetainedTableFunctionRows::into_uncontrolled)
}

pub fn build_table_function_row_stream_with_control(
    context: &TableFunctionContext<'_>,
    call: TableFunctionCall<'_>,
    row: Option<&crate::OwnedPhysicalRow>,
    control: &ProductionControl<'_>,
) -> Result<RetainedTableFunctionRows, SQLError> {
    build_table_scan(context, call, row, control, None)
}

pub fn build_table_scan<'a>(
    context: &TableFunctionContext<'_>,
    call: TableFunctionCall<'_>,
    row: Option<&crate::OwnedPhysicalRow>,
    control: &ProductionControl<'_>,
    cypher: Option<&'a dyn crate::query::cypher::CypherTableRuntime>,
) -> Result<super::TableFunctionScan<'a>, SQLError> {
    control.check()?;
    if let Some(binding) = call.binding {
        context.eval_hook.require_builtin_execute(binding)?;
    }
    let ordinality = call.ordinality;
    let names = ResultColumns {
        aliases: call.column_aliases,
        ordinality,
        control: *control,
    };
    let mut output =
        build_table_function_value_row_stream_with_row(context, call, row, names, cypher)?;
    let cancellation = context.runtime.cancellation_token();
    output.rows = crate::SQLRowStream::from_source(CancellableRows {
        rows: output.rows,
        cancellation,
    });
    if !ordinality {
        return Ok(output);
    }
    let mut next = Some(1_i64);
    output.rows = output.rows.map_rows(move |row| {
        let ordinal = next.ok_or_else(|| SQLError::Routine {
            sqlstate: "22003".into(),
            message: "WITH ORDINALITY counter exceeds bigint".into(),
        })?;
        next = ordinal.checked_add(1);
        Ok(row.append_values(vec![Value::Int(ordinal)]))
    });
    Ok(output)
}

struct CancellableRows<'a> {
    rows: crate::SQLRowStream<'a, crate::PhysicalRow>,
    cancellation: uqa_core::CancellationToken,
}

impl crate::SQLRowSource<crate::PhysicalRow> for CancellableRows<'_> {
    fn next_row(&mut self) -> Result<Option<crate::PhysicalRow>, SQLError> {
        self.cancellation.check()?;
        self.rows.next().transpose()
    }

    fn close(&mut self) -> Result<(), SQLError> {
        self.rows.close()
    }
}

/// The output columns of a built-in set-returning call, including its ordinality column. They follow from the call's name, aliases and argument count, never from argument values, so a FROM item can describe its rows before it evaluates the call, as `PostgreSQL` does until the first row is requested. `None` for a function whose columns only its result reveals.
pub fn deferred_table_function_columns(
    call: &TableFunctionCall<'_>,
) -> Option<Result<Vec<String>, SQLError>> {
    // A named array element needs the descriptor from the invoking catalog.
    if call
        .binding
        .and_then(uqa_sql::ast::FunctionBinding::composite_element_oid)
        .is_some()
    {
        return None;
    }
    deferred_table_function_columns_with_control(call, None, &ProductionControl::uncontrolled())
        .transpose()
        .map(|result| {
            result.map(|columns| {
                columns
                    .into_uncontrolled()
                    .expect("ordinary function columns")
            })
        })
}

pub(crate) fn deferred_table_function_columns_with_control(
    call: &TableFunctionCall<'_>,
    catalog: Option<&dyn uqa_sql::expr::composites::CompositeTypeCatalog>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<Vec<String>>>, SQLError> {
    if call
        .binding
        .and_then(uqa_sql::ast::FunctionBinding::scalar_source_entry)
        .is_some()
    {
        return scalar_columns(call, control).map(Some);
    }
    streaming_builtin(call, control)?
        .map(|name| builtin_columns(&name, call, catalog, control))
        .transpose()
}

fn scalar_columns(
    call: &TableFunctionCall<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<String>>, SQLError> {
    uqa_sql::semantics::bound_table_function_empty_schema_with_control(
        call.name,
        call.binding,
        call.output_name,
        call.alias,
        call.column_aliases,
        call.args.len(),
        call.ordinality,
        control,
    )
}

/// The dispatch name of a built-in set-returning function that this module streams.
fn streaming_builtin<'a>(
    call: &TableFunctionCall<'a>,
    control: &ProductionControl<'_>,
) -> Result<Option<uqa_sql::semantics::FunctionName<'a>>, SQLError> {
    if call.binding.is_some_and(|binding| !binding.builtin) {
        return Ok(None);
    }
    if ModelReport::for_call(call.name, call.binding).is_some() {
        return Ok(Some(uqa_sql::semantics::FunctionName::Borrowed(call.name)));
    }
    if SeriesFunction::recognizes(call.name, call.binding) {
        return Ok(Some(uqa_sql::semantics::FunctionName::Borrowed(
            SeriesFunction::NAME,
        )));
    }
    if UnnestFunction::for_call(call.name, call.binding).is_some() {
        return Ok(Some(uqa_sql::semantics::FunctionName::Borrowed(
            UnnestFunction::NAME,
        )));
    }
    if let Some(function) = JSONFunction::source(call.name, call.binding) {
        return Ok(Some(uqa_sql::semantics::FunctionName::Borrowed(
            function.entry.name,
        )));
    }
    if let Some(operation) = CatalogRecord::for_call(call.name, call.binding) {
        return Ok(Some(uqa_sql::semantics::FunctionName::Borrowed(
            operation.identity().name,
        )));
    }
    let lower =
        uqa_sql::semantics::builtin_function_dispatch_name_with_control(call.name, control)?;
    Ok(matches!(
        lower.as_str(),
        "pg_listening_channels"
            | "regexp_matches"
            | "regexp_split_to_table"
            | "string_to_table"
            | "aclexplode"
    )
    .then_some(lower))
}

fn builtin_columns(
    lower: &str,
    call: &TableFunctionCall<'_>,
    catalog: Option<&dyn uqa_sql::expr::composites::CompositeTypeCatalog>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<String>>, SQLError> {
    if let Some(columns) = uqa_sql::semantics::element_columns_with_control(
        catalog,
        call.binding,
        call.column_aliases,
        !call.column_types.is_empty(),
        call.ordinality,
        control,
    )? {
        return Ok(columns);
    }
    let width = match (
        CatalogRecord::for_call(call.name, call.binding),
        ModelReport::for_call(call.name, call.binding),
    ) {
        (Some(operation), _) => Some(operation.output_names().len()),
        (_, Some(report)) => Some(report.columns().0.len()),
        _ => match UnnestFunction::for_call(call.name, call.binding) {
            Some(UnnestFunction::Lexemes) => Some(UnnestFunction::LEXEME_COLUMNS.len()),
            Some(_) => Some(call.args.len()),
            None => None,
        },
    };
    if let Some(width) = width {
        uqa_sql::semantics::validate_table_function_alias_count_with_control(
            call.alias.unwrap_or(call.output_name),
            width + usize::from(call.ordinality),
            call.column_aliases.len(),
            control,
        )?;
    }
    uqa_sql::semantics::bound_table_function_empty_schema_with_control(
        lower,
        call.binding,
        call.output_name,
        call.alias,
        call.column_aliases,
        call.args.len(),
        call.ordinality,
        control,
    )
}

#[allow(clippy::similar_names)]
fn build_table_function_value_row_stream_with_row<'a>(
    context: &TableFunctionContext<'_>,
    call: TableFunctionCall<'_>,
    row: Option<&crate::OwnedPhysicalRow>,
    names: ResultColumns<'_>,
    cypher: Option<&'a dyn crate::query::cypher::CypherTableRuntime>,
) -> Result<super::TableFunctionScan<'a>, SQLError> {
    if let Some(scan) = call
        .binding
        .and_then(uqa_sql::ast::FunctionBinding::model_binding)
    {
        return model_rows(context, &call, row, names, scan);
    }
    if let Some(binding) = call
        .binding
        .filter(|binding| binding.scalar_source_entry().is_some())
    {
        let columns = scalar_columns(&call, &names.control)?;
        let mut cells = uqa_core::memory::ProductionVec::new(names.control);
        let value = with_scalar_context(context, &call, row, |args, scalar| {
            crate::scalar::eval_scalar_source(call.name, binding, args, scalar, &names.control)
        })?;
        cells.push_produced(value)?;
        let row = crate::PhysicalRow::from_produced_values(cells.finish()?);
        return Ok(TableFunctionRows::new(
            columns,
            crate::SQLRowStream::new(std::iter::once(Ok(row))),
        ));
    }
    if let Some(name) = streaming_builtin(&call, &names.control)? {
        return stream_catalog_overload(context, call, row, &name, names);
    }
    let TableFunctionCall { name, binding, .. } = call;
    let identity = name.to_ascii_lowercase();
    let lower = uqa_sql::semantics::builtin_function_dispatch_name(&identity);
    if binding.is_none_or(|binding| binding.builtin)
        && context.runtime.has_table_function(&identity)
    {
        let call_args = evaluate_arguments(context, &call, row)?;
        if call_args.iter().any(|(name, _)| name.is_some()) {
            return Err(uqa_sql::expr::unknown_function_error(&lower, &call_args));
        }
        let evaluated = call_args
            .into_iter()
            .map(|(_, value)| value)
            .collect::<Vec<_>>();
        let evaluated = uqa_sql::expr::enums::render_host_arguments(
            context.eval_hook.enum_labels(),
            &evaluated,
        )?;
        let result = context
            .runtime
            .lookup_table_function(&identity)
            .map(|registration| {
                let mut result = registration
                    .function
                    .call_stream_with_context(context.runtime.function_context, &evaluated)?;
                if let Err(error) = super::validate_registered_columns(
                    name,
                    registration.function.output_columns(),
                    &result.columns,
                ) {
                    return Err(result.rows.fail(error));
                }
                Ok(result)
            })
            .ok_or_else(|| {
                SQLError::Internal(format!(
                    "registered table function `{name}` disappeared during execution"
                ))
            })??;
        return returned_table_function_stream(name, result, &names.control)?
            .name_returned_columns(names);
    }

    build_table_function_rows_with_row(context, call, row, names, cypher)
}

fn model_rows(
    context: &TableFunctionContext<'_>,
    call: &TableFunctionCall<'_>,
    row: Option<&crate::OwnedPhysicalRow>,
    names: ResultColumns<'_>,
    binding: &uqa_sql::catalog::extensions::ModelScanBinding,
) -> Result<RetainedTableFunctionRows, SQLError> {
    use uqa_core::memory::ProductionVec;
    let control = &names.control;
    let signature = context.routines.lookup.model_signature(
        uqa_sql::catalog::extensions::ScanRequest::Bound(binding.target),
        control,
    )?;
    let columns = uqa_sql::semantics::apply_table_function_aliases_with_control(
        &signature.columns,
        call.column_aliases,
        call.ordinality,
        control,
    )?;
    let arguments = evaluate_arguments(context, call, row)?;
    if arguments.len() != signature.parameters.len() {
        return Err(SQLError::Internal(
            "stored data model argument count changed".into(),
        ));
    }
    let mut values = ProductionVec::new(*control);
    for ((_, value), ty) in arguments
        .into_iter()
        .zip(signature.parameters.iter())
        .skip(uqa_sql::catalog::extensions::ModelSignature::SELECTORS.len())
    {
        let input = control.retain_external_value(value)?;
        let value = uqa_sql::assignment::conversion::convert_value_to_argument_with_control(
            input,
            ty,
            context.eval_hook,
            control,
        )?;
        values.push_produced(value)?;
    }
    let rows = context.session.model_scan(binding, values.finish()?)?;
    Ok(TableFunctionRows::new(columns, rows))
}

fn stream_catalog_overload(
    context: &TableFunctionContext<'_>,
    call: TableFunctionCall<'_>,
    row: Option<&crate::OwnedPhysicalRow>,
    name: &str,
    names: ResultColumns<'_>,
) -> Result<RetainedTableFunctionRows, SQLError> {
    let call_args = evaluate_arguments(context, &call, row)?;
    let empty = crate::RowSchema::default();
    let selected = if call.binding.is_none() {
        uqa_sql::semantics::resolve_runtime_table_function_binding(
            context.routines.lookup,
            call.name,
            call.args,
            &call_args,
            row.map_or(&empty, |row| &row.schema),
            context.params,
            context.resolver,
        )?
    } else {
        None
    };
    let binding = selected.as_ref().or(call.binding);
    if let Some(binding) = binding.filter(|binding| !binding.builtin) {
        let record =
            (!call.column_types.is_empty()).then_some((call.column_aliases, call.column_types));
        let result = crate::routines::invocation::call_bound_user_table_function(
            &context.routines,
            binding,
            &call_args,
            record,
        )
        .ok_or_else(|| SQLError::Internal("selected table function disappeared".into()))??;
        return returned_table_function_rows(call.name, result)?.name_returned_columns(names);
    }
    if let Some(binding) = selected.as_ref() {
        context.eval_hook.require_builtin_execute(binding)?;
    }
    let call = TableFunctionCall { binding, ..call };
    let columns = builtin_columns(
        name,
        &call,
        context.routines.lookup.composite_types(),
        &names.control,
    )?;
    if let Some(function) = JSONFunction::source(call.name, binding) {
        let rows = uqa_sql::expr::json_source_rows(
            function,
            binding,
            &call_args,
            (call.column_aliases, call.column_types),
            context.eval_hook,
            &names.control,
        )?;
        return Ok(TableFunctionRows::new(
            columns,
            crate::SQLRowStream::new(
                rows.map(|row| Ok(crate::PhysicalRow::from_produced_values(row))),
            ),
        ));
    }
    if let Some(report) = ModelReport::for_call(call.name, binding) {
        ModelReport::check_arguments(call_args.len())?;
        let rows = crate::catalog::extensions::instances::reports::rows(
            context.session.extension_catalog(),
            report,
            &names.control,
        );
        return Ok(TableFunctionRows::new(columns, rows));
    }
    if let Some(
        selected @ uqa_sql::ast::FunctionBinding {
            dispatch: Some(uqa_sql::ast::FunctionDispatch::CatalogRecord(operation)),
            ..
        },
    ) = binding
    {
        let rows = record_function_rows(context, *operation, selected, &call_args, &names.control)?;
        return Ok(TableFunctionRows::new(columns, rows));
    }
    let unnest = UnnestFunction::for_call(call.name, binding);
    let evaluated = if unnest == Some(UnnestFunction::Lexemes) {
        call_args.into_iter().map(|(_, value)| value).collect()
    } else {
        builtin_arguments(name, call_args)?
    };
    // The regular-expression functions read the call's input collation, `PostgreSQL`'s `inputcollid`.
    let collation = uqa_sql::ast::FunctionBinding::selected_input_collation(binding);
    let rows = if let Some(series) = SeriesFunction::selected(binding, &names.control)? {
        let rows = series.rows(evaluated, context.eval_hook, &names.control)?;
        crate::SQLRowStream::new(rows.map(|row| row.map(crate::PhysicalRow::from_produced_values)))
    } else if let Some(function) = unnest {
        super::unnest::rows(
            function,
            context,
            &call,
            row.map_or(&empty, |row| &row.schema),
            columns.len().saturating_sub(usize::from(call.ordinality)),
            evaluated,
        )?
    } else {
        builtin_value_rows(context, name, evaluated, collation)?
    };
    Ok(TableFunctionRows::new(columns, rows))
}

fn record_function_rows(
    context: &TableFunctionContext<'_>,
    operation: CatalogRecord,
    binding: &uqa_sql::ast::FunctionBinding,
    arguments: &[(Option<String>, Value)],
    control: &ProductionControl<'_>,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    if operation.object_address() {
        let result = context
            .eval_hook
            .call_bound_builtin_function_with_control(binding, arguments, control)
            .ok_or_else(|| SQLError::Internal("missing catalog record evaluator".into()))??;
        let row = super::records::record_row(result, operation.output_names().len(), control)?;
        return Ok(crate::SQLRowStream::new(std::iter::once(Ok(row))));
    }
    let invocation = binding.invocation.as_deref();
    // Strictness applies to the declared array. A NULL supplied by an expanded
    // call is one element of a non-NULL array.
    let expanded_element = |index: usize| {
        invocation.is_some_and(|call| {
            matches!(
                call.variadic_mode,
                uqa_sql::ast::RoutineVariadicMode::Expanded { parameter_index }
                    if call.argument_positions.get(index) == Some(&parameter_index)
            )
        })
    };
    if operation.returns_set()
        && operation.entry().strict
        && arguments
            .iter()
            .enumerate()
            .any(|(index, (_, value))| matches!(value, Value::Null) && !expanded_element(index))
    {
        return Ok(crate::SQLRowStream::new(std::iter::empty()));
    }
    session_record_rows(context, operation, invocation, arguments, control)
}

fn session_record_rows(
    context: &TableFunctionContext<'_>,
    operation: CatalogRecord,
    invocation: Option<&uqa_sql::ast::RoutineInvocationBinding>,
    arguments: &[(Option<String>, Value)],
    control: &ProductionControl<'_>,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    use uqa_sql::catalog::server_configuration::ConfigurationView;
    if matches!(
        operation,
        CatalogRecord::WALSenders | CatalogRecord::WALReceiver
    ) {
        return context.session.wal_activity_rows(operation, control);
    }
    if operation.slot_administration()
        || matches!(
            operation,
            CatalogRecord::ReplicationSlots | CatalogRecord::ReplicationSlotStats
        )
    {
        return context
            .session
            .replication_slot_rows(operation, invocation, arguments, control);
    }
    if operation.server_statistics() {
        return crate::catalog::projection::cumulative_statistics::server::stream(
            context.session.statistics_view(),
            operation,
            arguments,
        );
    }
    match (operation, arguments) {
        (CatalogRecord::Config, []) => context
            .session
            .configuration_rows(ConfigurationView::Build, control),
        (CatalogRecord::FileSettings, []) => context
            .session
            .configuration_rows(ConfigurationView::FileSettings, control),
        (CatalogRecord::HBAFileRules, []) => context
            .session
            .configuration_rows(ConfigurationView::HBAFileRules, control),
        (CatalogRecord::IdentFileMappings, []) => context
            .session
            .configuration_rows(ConfigurationView::IdentFileMappings, control),
        (CatalogRecord::BackendMemoryContexts, []) => context.session.backend_memory_rows(control),
        (CatalogRecord::ReplicationOriginStatus, []) => context.session.origin_status_rows(control),
        (CatalogRecord::ActiveIO, []) => context.session.active_io_rows(control),
        (CatalogRecord::SharedMemoryAllocations, []) => context.session.shared_memory_rows(
            uqa_sql::catalog::shared_memory::SharedMemoryView::Allocations,
            control,
        ),
        (CatalogRecord::SharedMemoryAllocationsNUMA, []) => context.session.shared_memory_rows(
            uqa_sql::catalog::shared_memory::SharedMemoryView::NUMA,
            control,
        ),
        (
            CatalogRecord::AvailableExtensions
            | CatalogRecord::AvailableExtensionVersions
            | CatalogRecord::ExtensionUpdatePaths,
            _,
        ) => crate::catalog::projection::extension_rows(
            &context.session.extension_catalog(),
            operation,
            arguments,
            control,
        ),
        (CatalogRecord::PublicationTables, _) => {
            context.session.publication_table_rows(arguments, control)
        }
        (CatalogRecord::PreparedTransactions, []) => {
            context.session.prepared_transaction_rows(control)
        }
        (CatalogRecord::Locks, []) => context.session.lock_status_rows(),
        (CatalogRecord::Activity, [(_, value)]) => activity_rows(context, value, control),
        (CatalogRecord::WaitEvents, []) => Ok(crate::catalog::projection::wait_events::stream()),
        (CatalogRecord::Progress, [(_, Value::Str(command))]) => {
            context.session.backend_progress_rows(
                uqa_sql::catalog::backend_progress::ProgressCommand::parse(command)?,
            )
        }
        (CatalogRecord::MCVListItems, [(_, Value::Bytes(bytes))]) => {
            mcv_items(context, bytes, control)
        }
        (CatalogRecord::ParserTokensByOID, [(_, Value::Int(oid))]) => parser_token_types(*oid),
        (CatalogRecord::ParserTokensByName, [(_, Value::Str(name))]) => {
            parser_token_types(context.session.text_search_parser_oid(name, control)?)
        }
        (CatalogRecord::MultiXactMembers, [(_, value)]) => {
            multi_xact_members(context, value, control)
        }
        _ => Err(uqa_sql::expr::unknown_function_error(
            operation.identity().name,
            arguments,
        )),
    }
}

fn activity_rows(
    context: &TableFunctionContext<'_>,
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    use uqa_sql::catalog::operators::OperandType;
    if matches!(value, Value::Null) {
        return context.session.backend_activity_rows(None);
    }
    let pid = uqa_sql::expr::cast_value_from_with_control(
        value,
        OperandType::Int4.catalog_name(),
        None,
        control,
    )?;
    let Value::Int(pid) = *pid else {
        return Err(SQLError::Internal(
            "backend PID did not resolve to integer".into(),
        ));
    };
    let pid = i32::try_from(pid).map_err(|_| SQLError::Internal("invalid integer PID".into()))?;
    context
        .session
        .backend_activity_rows((pid != -1).then_some(pid))
}

/// Output functions can consult the statement catalog only while the call
/// owns it. Retain the formatted values until the row stream closes.
fn mcv_items(
    context: &TableFunctionContext<'_>,
    bytes: &[u8],
    control: &ProductionControl<'_>,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    let catalog = uqa_sql::expr::EngineValueCatalog(context.eval_hook);
    let list = uqa_sql::catalog::statistics::data::common::CommonList::read(
        bytes,
        Some(&catalog),
        *control,
    )?;
    let mut rows = uqa_core::memory::ProductionVec::new(*control);
    rows.reserve(list.len())?;
    for index in 0..list.len() {
        rows.push_produced(list.projected_item(index, Some(&catalog), *control)?)?;
    }
    let (rows, memory) = rows.finish()?.into_parts();
    Ok(crate::SQLRowStream::new(rows.into_iter().enumerate().map(
        move |(index, [values, nulls, frequency, base])| {
            let _retained = &memory;
            let position = i64::try_from(index)
                .map_err(|_| SQLError::Internal("MCV item index overflow".into()))?;
            Ok(crate::PhysicalRow::from_values(vec![
                Value::Int(position),
                values,
                nulls,
                frequency,
                base,
            ]))
        },
    )))
}

fn multi_xact_members(
    context: &TableFunctionContext<'_>,
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    use uqa_sql::catalog::operators::OperandType;
    use uqa_storage::mvcc::MultiXactLookup;
    let converted;
    let xid = if let Value::Int(xid) = value {
        *xid
    } else {
        converted = uqa_sql::expr::cast_value_from_with_control(
            value,
            OperandType::Xid.catalog_name(),
            None,
            control,
        )?;
        let Value::Int(xid) = *converted else {
            return Err(SQLError::Internal(
                "xid input did not produce a transaction ID".into(),
            ));
        };
        xid
    };
    let id = u32::try_from(xid)
        .ok()
        .and_then(std::num::NonZeroU32::new)
        .ok_or_else(|| SQLError::Routine {
            sqlstate: "22023".into(),
            message: format!("invalid MultiXactId: {xid}"),
        })?;
    let members = match context.session.lookup_multi_xact(id)? {
        MultiXactLookup::Members(members) => members,
        MultiXactLookup::BeforeRetention => {
            return Err(SQLError::Routine {
                sqlstate: "XX000".into(),
                message: format!("MultiXactId {id} does no longer exist -- apparent wraparound"),
            })
        }
        MultiXactLookup::NotCreated => {
            return Err(SQLError::Routine {
                sqlstate: "XX000".into(),
                message: format!(
                    "MultiXactId {id} has not been created yet -- apparent wraparound"
                ),
            })
        }
    };
    Ok(crate::SQLRowStream::new((0..members.members().len()).map(
        move |i| {
            let member = members.members()[i];
            Ok(crate::PhysicalRow::from_values(vec![
                Value::Int(i64::from(member.xid.get())),
                Value::Str(member.status.sql_name().into()),
            ]))
        },
    )))
}

fn parser_token_types(oid: i64) -> Result<crate::PhysicalProjectRows, SQLError> {
    use uqa_sql::catalog::text_search::{default_token_types, DEFAULT_PARSER_OID};

    if oid != i64::from(DEFAULT_PARSER_OID) {
        return Err(SQLError::Routine {
            sqlstate: "XX000".into(),
            message: format!("cache lookup failed for text search parser {oid}"),
        });
    }
    Ok(crate::SQLRowStream::new(default_token_types().map(
        |(id, alias, description)| {
            Ok(crate::PhysicalRow::from_values(vec![
                Value::Int(i64::from(id)),
                Value::Str(alias.into()),
                Value::Str(description.into()),
            ]))
        },
    )))
}

/// Evaluate arguments once in their calling scope before choosing a dynamically typed overload.
fn evaluate_arguments(
    context: &TableFunctionContext<'_>,
    call: &TableFunctionCall<'_>,
    row: Option<&crate::OwnedPhysicalRow>,
) -> Result<Vec<(Option<String>, Value)>, SQLError> {
    with_scalar_context(context, call, row, |arguments, ctx| {
        crate::scalar::eval_bound_call_arguments(call.binding, arguments, ctx)
    })
}

fn with_scalar_context<T>(
    context: &TableFunctionContext<'_>,
    call: &TableFunctionCall<'_>,
    row: Option<&crate::OwnedPhysicalRow>,
    evaluate: impl FnOnce(&[ScalarExpr], &ScalarEvalContext<'_>) -> Result<T, SQLError>,
) -> Result<T, SQLError> {
    let subquery_arena = PlanSubqueryArena::new(context.subqueries, Some(context.subquery_runner));
    let scalar_context = ScalarEvalContext::from_outer_row(row, context.params);
    let mut scalar_context = scalar_context
        .with_function_hook(context.eval_hook)
        .with_subquery_runner(&subquery_arena);
    if let Some(states) = call.function_states {
        scalar_context = scalar_context.with_function_states(states);
    }
    // Arguments bind like any other expression: catalog-typed calls such as `enum_range(NULL::mood)` select their operation from declared types.
    let empty = crate::RowSchema::default();
    let schema = row.map_or(&empty, |row| &row.schema);
    let bound = call.function_states.is_none().then(|| {
        call.args
            .iter()
            .map(|argument| {
                uqa_sql::bind_type_introspection_with_resolver(
                    argument.clone(),
                    schema,
                    context.params,
                    context.resolver,
                )
            })
            .collect::<Vec<_>>()
    });
    evaluate(bound.as_deref().unwrap_or(call.args), &scalar_context)
}

fn builtin_arguments(
    lower: &str,
    call_args: Vec<(Option<String>, Value)>,
) -> Result<Vec<Value>, SQLError> {
    // Named arguments take their declared positions as in a scalar call; a function without such a signature is undefined.
    if call_args.iter().any(|(name, _)| name.is_some()) {
        return Ok(uqa_sql::expr::builtin_named_args(
            lower,
            &call_args,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )?
        .ok_or_else(|| uqa_sql::expr::unknown_function_error(lower, &call_args))?
        .into_parts()
        .0);
    }
    Ok(call_args.into_iter().map(|(_, value)| value).collect())
}

/// The positional rows of a streaming built-in over its evaluated arguments and input collation.
fn builtin_value_rows(
    context: &TableFunctionContext<'_>,
    lower: &str,
    evaluated: Vec<Value>,
    collation: u32,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    let catalog = uqa_sql::expr::EngineValueCatalog(context.eval_hook);
    let collation = uqa_sql::catalog::collations::InputCollation::new(collation, Some(&catalog));
    let values: Box<dyn Iterator<Item = Value> + Send> = match lower {
        "pg_listening_channels" => {
            uqa_sql::semantics::table_function_arguments::require_no_arguments(lower, &evaluated)?;
            Box::new(
                context
                    .session
                    .listening_channels()
                    .into_iter()
                    .map(Value::Str),
            )
        }
        "regexp_matches" => {
            return super::regular_expressions::regexp_matches_row_stream(&evaluated, collation);
        }
        "regexp_split_to_table" => {
            return super::regular_expressions::regexp_split_to_table_row_stream(
                &evaluated, collation,
            );
        }
        "string_to_table" => string_to_table_values(evaluated)?,
        "aclexplode" => {
            return super::acl::aclexplode_rows(&|name| context.session.role_oid(name), evaluated);
        }
        _ => {
            return Err(SQLError::Internal(format!(
                "streaming table function `{lower}` reached an unsupported dispatch branch"
            )));
        }
    };
    Ok(crate::SQLRowStream::new(values.map(|value| {
        Ok(crate::PhysicalRow::from_values(vec![value]))
    })))
}
