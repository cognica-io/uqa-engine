//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical assembly for table-function sources and `ROWS FROM` groups.

use super::{
    attach_closed_qualifier_filter, resolve_user_table_function_with_control,
    validate_table_function_alias_count_with_control,
    validate_table_function_column_definition_with_control, CTEScope, ColumnPrune,
    PhysicalOperator, QualifierFilters, RowsFromOperator, SQLError, SQLParam, SourceContext,
    SourcePlan, TableFunctionCall, TableFunctionTypeRequest,
};
use uqa_core::memory::{Produced, ProductionControl};
use uqa_sql::{
    ast::FunctionBinding,
    plan::TableFunctionPlan,
    semantics::{ControlledUserTableFunction, TableFunctionAnalysis},
};

#[cfg(test)]
#[path = "function_source/tests/runtime.rs"]
mod test_support;
#[cfg(test)]
mod tests;

mod prepared_call;
mod prepared_group;
use prepared_call::{deferred_function_rows, PreparedFunctionCall, SharedFunctionCall};
pub(super) use prepared_call::{prepare_function_arguments, FunctionArguments};
pub(super) use prepared_group::PreparedFunctionGroup;

#[derive(Clone, Copy)]
struct FunctionProjection<'a> {
    emit_lock_origins: bool,
    control: uqa_core::memory::ProductionControl<'a>,
}

impl FunctionProjection<'_> {
    fn group<'a, M: Send + 'a>(
        self,
        operator: RowsFromOperator<'a, M>,
        qualifier: &str,
        column_aliases: &[String],
        prune: Option<&ColumnPrune>,
        retain: impl FnOnce(&RowsFromOperator<'a, M>) -> Result<(), SQLError>,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        let (operator, layout) = operator.finish_construction(|input| {
            validate_table_function_alias_count_with_control(
                qualifier,
                input.row_schema().len(),
                column_aliases.len(),
                &self.control,
            )?;
            let wanted = crate::query::source_projection::wanted_source_columns(prune, qualifier);
            let layout = crate::ColumnSelection::prepare_source_projection(
                input,
                qualifier,
                column_aliases,
                wanted,
                self.emit_lock_origins,
                &self.control,
            )?;
            retain(input)?;
            Ok(layout)
        })?;
        Ok(layout.attach(Box::new(operator)))
    }
}

struct FunctionSource<'a> {
    name: &'a str,
    binding: Option<&'a FunctionBinding>,
    output_name: &'a str,
    relations: Option<&'a uqa_sql::ast::OperatorJoinRelations>,
    args: &'a [uqa_sql::ScalarExpr],
    alias: Option<&'a str>,
    column_aliases: &'a [String],
    ordinality: bool,
    column_types: &'a [String],
}

impl<'a> FunctionSource<'a> {
    fn group_member(function: &'a TableFunctionPlan) -> Self {
        Self {
            name: &function.name,
            binding: function.binding.as_ref(),
            output_name: &function.output_name,
            relations: function.relations.as_ref(),
            args: &function.args,
            alias: None,
            column_aliases: &function.column_aliases,
            ordinality: false,
            column_types: &function.column_types,
        }
    }
}

/// Build the physical operator for a single table-function source.
pub(super) fn build_function_source_operator<'a, S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'a, S>,
    from: &SourcePlan,
    params: &'a [SQLParam],
    ctes: &mut CTEScope<S>,
    prune: Option<&ColumnPrune>,
    filters: Option<&QualifierFilters>,
) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
    let SourcePlan::Function {
        name,
        binding,
        output_name,
        relations,
        args,
        alias,
        column_aliases,
        ordinality,
        column_types,
    } = from
    else {
        unreachable!("table-function source builder called for a different source kind")
    };
    build_table_function_operator(
        context,
        FunctionSource {
            name,
            binding: binding.as_ref(),
            output_name,
            relations: relations.as_ref(),
            args,
            alias: alias.as_deref(),
            column_aliases,
            ordinality: *ordinality,
            column_types,
        },
        params,
        ctes,
        prune,
        filters,
    )
}

/// Build a `ROWS FROM` group by resolving every member independently, then
/// streaming their rows through `PostgreSQL`'s zip-longest/NULL-pad contract.
pub(super) fn build_function_group_source_operator<'a, S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'a, S>,
    from: &SourcePlan,
    params: &'a [SQLParam],
    ctes: &mut CTEScope<S>,
    prune: Option<&ColumnPrune>,
    filters: Option<&QualifierFilters>,
) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
    let SourcePlan::FunctionGroup {
        functions,
        alias,
        column_aliases,
        ordinality,
    } = from
    else {
        unreachable!("function-group source builder called for a different source kind")
    };
    let first = functions
        .first()
        .ok_or_else(|| SQLError::Internal("ROWS FROM group has no functions".into()))?;
    let resources = context.ctes.production_resources()?;
    let qualifier = alias.as_deref().unwrap_or(&first.output_name);
    let projection = FunctionProjection {
        emit_lock_origins: ctes.lock_identities.emit,
        control: resources.control(),
    };
    let group = RowsFromOperator::from_members(
        functions.len(),
        *ordinality,
        None,
        &projection.control,
        |index| {
            build_table_function_operator(
                context,
                FunctionSource::group_member(&functions[index]),
                params,
                ctes,
                None,
                None,
            )
        },
    )?;
    let operator = projection.group(group, qualifier, column_aliases, prune, |_| Ok(()))?;
    attach_closed_qualifier_filter(operator, qualifier, filters, context, params, ctes)
}

fn build_table_function_operator<'a, S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'a, S>,
    source: FunctionSource<'_>,
    params: &'a [SQLParam],
    ctes: &mut CTEScope<S>,
    prune: Option<&ColumnPrune>,
    filters: Option<&QualifierFilters>,
) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
    let outer_row = ctes.row_lock_outer_row().cloned();
    let hook = context.relational.expression_scope(ctes)?;
    let resources = context.ctes.production_resources()?;
    let projection = FunctionProjection {
        emit_lock_origins: ctes.lock_identities.emit,
        control: resources.control(),
    };
    let initialized = initialize_function_source(
        context,
        &source,
        params,
        ctes,
        &hook,
        outer_row,
        &projection.control,
    )?;
    let operator = initialized.operator(&source, prune, projection)?;
    attach_closed_qualifier_filter(
        operator,
        source.alias.unwrap_or(source.output_name),
        filters,
        context,
        params,
        ctes,
    )
}

struct InitializedFunctionSource<'a> {
    schema: crate::RowSchema,
    rows: FunctionRows<'a>,
    prepared: Option<SharedFunctionCall>,
}

impl<'a> InitializedFunctionSource<'a> {
    fn operator(
        self,
        source: &FunctionSource<'_>,
        prune: Option<&ColumnPrune>,
        projection: FunctionProjection<'_>,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        let mut operator = crate::PhysicalRowIteratorScan::from_stream_with_control(
            self.schema,
            self.rows,
            &projection.control,
        )?;
        if let Some(access) = source
            .binding
            .and_then(FunctionBinding::model_binding)
            .and_then(|scan| scan.access.as_ref())
        {
            let control = &projection.control;
            let mut order = uqa_core::memory::ProductionVec::new(*control);
            for item in &access.order {
                let key = crate::PhysicalOrder {
                    position: item.key.position as usize,
                    nullable: item.nullable,
                    descending: item.key.descending,
                    nulls_first: Some(item.key.nulls_first),
                };
                order.push_produced(control.finish(key, control.empty_reservation())?)?;
            }
            operator.retain_order(order.finish()?, control);
        }
        crate::query::source_projection::qualify_source_with_control(
            operator,
            None,
            source.alias.unwrap_or(source.output_name),
            prune,
            &[],
            projection.emit_lock_origins,
            &projection.control,
        )
    }
}

fn initialize_function_source<'a, S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'a, S>,
    source: &FunctionSource<'_>,
    params: &'a [SQLParam],
    ctes: &CTEScope<S>,
    hook: &std::sync::Arc<dyn crate::query::set_projection::SetFunctionRuntime + 'a>,
    outer_row: Option<crate::OwnedPhysicalRow>,
    control: &ProductionControl<'_>,
) -> Result<InitializedFunctionSource<'a>, SQLError> {
    let input_schema = outer_row
        .as_ref()
        .map_or_else(crate::RowSchema::default, |row| row.schema.clone());
    let analysis = TableFunctionAnalysis {
        routines: context.relational.catalog,
        types: hook.as_ref(),
    };
    let selection = uqa_sql::semantics::resolve_table_function_with_control(
        TableFunctionAnalysis { ..analysis },
        source.name,
        source.binding,
        source.args,
        &input_schema,
        params,
        control,
    )?;
    let (resolved, binding) = match &selection {
        Some(uqa_sql::semantics::SelectedTableFunction::User(user)) => (Some(user), source.binding),
        Some(uqa_sql::semantics::SelectedTableFunction::Builtin(builtin)) => {
            (None, Some(&**builtin))
        }
        None => (None, source.binding),
    };
    validate_table_function_column_definition_with_control(
        context.relational.catalog,
        uqa_sql::semantics::ColumnDefinitionRequest {
            name: source.name,
            binding,
            user_function: resolved.map(|resolved| &**resolved.function),
            user_invocation: resolved.and_then(|resolved| resolved.binding.invocation.as_deref()),
            args: source.args,
            declared_types: source.column_types,
            column_names: source.column_aliases,
        },
        &input_schema,
        params,
        hook.as_ref(),
        control,
    )?;
    let call = TableFunctionCall {
        name: source.name,
        binding: resolved.map(|resolved| &*resolved.binding).or(binding),
        output_name: source.output_name,
        relations: source.relations,
        args: source.args,
        function_states: None,
        routine_descriptions: None,
        alias: source.alias,
        column_aliases: source.column_aliases,
        ordinality: source.ordinality,
        column_types: source.column_types,
    };
    let (columns, mut rows, prepared) = function_rows(
        context.relational.catalog,
        call,
        resolved,
        hook,
        params,
        outer_row,
        control,
    )?;
    if let Err(error) = validate_table_function_alias_count_with_control(
        source.alias.unwrap_or(source.output_name),
        columns.len(),
        source.column_aliases.len(),
        control,
    ) {
        return Err(rows.fail(error));
    }
    let schema = uqa_sql::binding::bind_table_function_result_schema(
        analysis,
        TableFunctionTypeRequest {
            name: source.name,
            binding,
            args: source.args,
            user_function: resolved.map(|resolved| &**resolved.function),
            user_invocation: resolved.and_then(|resolved| resolved.binding.invocation.as_deref()),
            declared_types: source.column_types,
            columns: &columns,
            ordinality: source.ordinality,
        },
        source.alias.unwrap_or(source.output_name),
        &input_schema,
        params,
        || crate::query::binding::binding_context_with_control(ctes, control),
        control,
    )
    .map_err(|error| rows.fail(error))?;
    Ok(InitializedFunctionSource {
        schema,
        rows,
        prepared,
    })
}

type InitializedRows<'a> = (
    Produced<Vec<String>>,
    FunctionRows<'a>,
    Option<SharedFunctionCall>,
);

type FunctionRows<'a> = crate::SQLRowStream<'a, crate::PhysicalRow>;

/// The output columns and rows of a function in FROM. `PostgreSQL` checks EXECUTE when it initializes a function scan and calls the function only when the scan's first row is requested; a call whose columns only its result reveals runs at once.
fn function_rows<'a>(
    catalog: &dyn uqa_sql::semantics::sets::SetFunctionCatalog,
    call: TableFunctionCall<'_>,
    resolved: Option<&ControlledUserTableFunction>,
    hook: &std::sync::Arc<dyn crate::query::set_projection::SetFunctionRuntime + 'a>,
    params: &'a [SQLParam],
    outer_row: Option<crate::OwnedPhysicalRow>,
    control: &ProductionControl<'_>,
) -> Result<InitializedRows<'a>, SQLError> {
    let deferred_columns = match (resolved, call.binding.and_then(FunctionBinding::model_scan)) {
        (Some(resolved), _) => {
            hook.require_user_function_execute(&resolved.function)?;
            Some(
                uqa_sql::semantics::user_table_function_columns_with_control(
                    catalog,
                    &resolved.function,
                    resolved.binding.invocation.as_deref(),
                    call.output_name,
                    call.alias,
                    call.column_aliases,
                    call.ordinality,
                    control,
                )?,
            )
        }
        (None, Some(bound)) => {
            let signature = catalog.model_signature(
                uqa_sql::catalog::extensions::ScanRequest::Bound(bound),
                control,
            )?;
            Some(
                uqa_sql::semantics::apply_table_function_aliases_with_control(
                    &signature.columns,
                    call.column_aliases,
                    call.ordinality,
                    control,
                )?,
            )
        }
        (None, None) => {
            let declared =
                catalog.registered_table_function_columns_with_control(call.name, control)?;
            let columns = match declared {
                Some(columns) if call.column_aliases.is_empty() && !call.ordinality => {
                    Some(columns)
                }
                Some(columns) => Some(
                    uqa_sql::semantics::apply_table_function_aliases_with_control(
                        &columns,
                        call.column_aliases,
                        call.ordinality,
                        control,
                    )?,
                ),
                None => {
                    crate::query::table_functions::deferred_table_function_columns_with_control(
                        &call,
                        catalog.composite_types(),
                        control,
                    )?
                }
            };
            if let Some(binding) = call.binding.filter(|binding| binding.builtin) {
                if columns.is_some() {
                    hook.require_builtin_execute(binding)?;
                }
            }
            columns
        }
    };
    let input_schema = outer_row
        .as_ref()
        .map_or_else(crate::RowSchema::default, |row| row.schema.clone());
    require_argument_function_execute(
        catalog,
        hook.as_ref(),
        call.args,
        &input_schema,
        params,
        control,
    )?;
    if let Some(columns) = deferred_columns {
        let bind = hook.routine_description_scope().is_some();
        let prepared = PreparedFunctionCall::capture(&call, bind, control, |argument| {
            if !bind {
                return Ok(argument.clone_with_control(control)?);
            }
            let expression = uqa_sql::bind_type_introspection_owned(
                argument.copy_for_rewrite(control)?,
                &input_schema,
                params,
                Some(hook.as_ref()),
                control,
            )?;
            Ok(expression.finish(control)?)
        })?;
        let rows = deferred_function_rows(
            std::sync::Arc::clone(&prepared),
            std::sync::Arc::clone(hook),
            params,
            outer_row,
            columns.len(),
            control,
        )?;
        return Ok((columns, rows, Some(prepared)));
    }
    let output =
        std::sync::Arc::clone(hook).table_source_rows(call, params, outer_row.as_ref(), control)?;
    Ok((output.columns, output.rows, None))
}

/// Initialize argument calls without evaluating them. Their retained routine identities must pass EXECUTE even when the scan is never fetched.
pub(super) fn require_argument_function_execute(
    catalog: &dyn uqa_sql::semantics::sets::SetFunctionCatalog,
    runtime: &dyn crate::query::set_projection::SetFunctionRuntime,
    arguments: &[uqa_sql::ScalarExpr],
    schema: &crate::RowSchema,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    for argument in arguments {
        argument.try_visit(&mut |expression| {
            control.check()?;
            if let uqa_sql::ScalarExpr::Func {
                name,
                binding,
                args,
                ..
            } = expression
            {
                if let Some(binding) = binding.as_ref().filter(|binding| binding.builtin) {
                    runtime.require_builtin_execute(binding)?;
                } else if let Some(resolved) = resolve_user_table_function_with_control(
                    TableFunctionAnalysis {
                        routines: catalog,
                        types: runtime,
                    },
                    name,
                    binding.as_ref(),
                    args,
                    schema,
                    params,
                    control,
                )? {
                    runtime.require_user_function_execute(&resolved.function)?;
                }
            }
            Ok::<_, SQLError>(true)
        })?;
    }
    Ok(())
}
