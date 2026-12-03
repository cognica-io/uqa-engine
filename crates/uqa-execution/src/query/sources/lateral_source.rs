//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lateral source execution and correlated query-block remapping.

use super::{
    build_join_operator_with_ctes, resolve_user_table_function_with_control,
    validate_table_function_column_definition_with_control, CteScope, SQLError, SQLParam,
    ScalarExpr, SourceContext, SourcePlan, TableFunctionCall,
};
use uqa_sql::expr::RowLookup;
use uqa_sql::semantics::TableFunctionAnalysis;

/// Enforce EXECUTE on each function of a lateral FROM item, which the join calls once per outer row, as `PostgreSQL` checks it when it initializes the scan, before any outer row is read.
pub(super) fn require_lateral_function_execute<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    source: &SourcePlan,
    input_schema: &crate::RowSchema,
    params: &[SQLParam],
    ctes: &CteScope<S>,
) -> Result<(), SQLError> {
    let (single, members) = match source {
        SourcePlan::Function {
            name,
            binding,
            args,
            ..
        } => (
            Some((name.as_str(), binding.as_ref(), args.as_slice())),
            &[][..],
        ),
        SourcePlan::FunctionGroup { functions, .. } => (None, functions.as_slice()),
        _ => return Ok(()),
    };
    let hook = context.relational.expression_scope(ctes)?;
    let resources = context.ctes.production_resources()?;
    let control = resources.control();
    let calls = members.iter().map(|function| {
        (
            function.name.as_str(),
            function.binding.as_ref(),
            function.args.as_slice(),
        )
    });
    for (name, binding, args) in single.into_iter().chain(calls) {
        match resolve_user_table_function_with_control(
            TableFunctionAnalysis {
                routines: context.relational.catalog,
                types: hook.as_ref(),
            },
            name,
            binding,
            args,
            input_schema,
            params,
            &control,
        )? {
            Some(resolved) => hook.require_user_function_execute(&resolved.function)?,
            None => {
                if let Some(binding) = binding.filter(|binding| binding.builtin) {
                    hook.require_builtin_execute(binding)?;
                }
            }
        }
        super::function_source::require_argument_function_execute(
            context.relational.catalog,
            hook.as_ref(),
            args,
            input_schema,
            params,
            &control,
        )?;
    }
    Ok(())
}

pub(super) struct IndexKey {
    outer_position: usize,
    qualifier: uqa_core::memory::Produced<String>,
    column: uqa_core::memory::Produced<String>,
}

impl IndexKey {
    pub(super) fn bind(
        join: &SourcePlan,
        inner_column: usize,
        left: &crate::RowSchema,
        right: &crate::RowSchema,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let SourcePlan::Join {
            right: inner,
            on: Some(on),
            ..
        } = join
        else {
            return Err(SQLError::Internal("index join requires an equality".into()));
        };
        let qualifier = inner
            .visible_qualifier()
            .ok_or_else(|| SQLError::Internal("index join requires a base relation".into()))?;
        let field = right.public_name(inner_column).ok_or_else(|| {
            SQLError::Internal("index join key is outside its table descriptor".into())
        })?;
        let position = |expr: &ScalarExpr, schema: &crate::RowSchema| match expr {
            ScalarExpr::QualifiedColumn { qualifier, column } => {
                schema.qualified_position(qualifier, column.as_str())
            }
            ScalarExpr::Column(column) => schema.unqualified_position(column.as_str()),
            _ => None,
        };
        let mut outer_position = None;
        uqa_sql::semantics::visit_filter_parts_with_control(on, control, &mut |term| {
            if let ScalarExpr::Binary {
                op: uqa_sql::ast::BinaryOp::Equal,
                lhs,
                rhs,
            } = term
            {
                for (outer, inner) in [(lhs, rhs), (rhs, lhs)] {
                    if position(inner, right) == Some(inner_column) {
                        if let Some(slot) = position(outer, left) {
                            let domain = |schema: &crate::RowSchema, position| {
                                schema.column_type(position).and_then(|ty| {
                                    uqa_sql::catalog::index::lookup::EqualityDomain::of(
                                        ty,
                                        schema.column_collation(position),
                                    )
                                })
                            };
                            if domain(left, slot)
                                .is_some_and(|outer| Some(outer) == domain(right, inner_column))
                            {
                                outer_position = Some(slot);
                            }
                        }
                    }
                }
            }
            Ok(())
        })?;
        let outer_position = outer_position.ok_or_else(|| {
            SQLError::Internal(
                "selected index join equality is absent from the bound inputs".into(),
            )
        })?;
        Ok(Self {
            outer_position,
            qualifier: control.copy_text(qualifier)?,
            column: control.copy_text(field)?,
        })
    }

    fn filter(
        &self,
        value: &uqa_core::Value,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_sql::plan::source_projection::QualifierFilters, SQLError> {
        use uqa_sql::plan::OwnedScalarExpr;
        let field = OwnedScalarExpr::column(
            control.copy_text(&self.column)?,
            Some(control.copy_text(&self.qualifier)?),
            control,
        )?;
        let key = OwnedScalarExpr::literal(control.copy_value(value)?, control)?;
        let equality = OwnedScalarExpr::binary(uqa_sql::ast::BinaryOp::Equal, field, key, control)?;
        let mut filters = uqa_sql::plan::source_projection::QualifierFilters::new();
        filters.push_owned(&self.qualifier, equality, control)?;
        Ok(filters)
    }
}

pub(super) struct QueryLateralSource<'a, S: Clone + 'static> {
    pub(super) index_key: Option<IndexKey>,
    pub(super) context: SourceContext<'a, S>,
    pub(super) right: uqa_core::memory::Produced<SourcePlan>,
    pub(super) on: Option<(
        crate::scalar::PreparedExpressions<uqa_core::memory::Produced<ScalarExpr>>,
        crate::SharedExpressionEvaluator<'a>,
    )>,
    /// The planner's predicates on the right relation's qualifiers, bound to `right_schema`. The planner removes them from the query block's residual filter, so every produced right row must satisfy them. An error names a column they read that the relation does not produce.
    pub(super) right_filter: Option<
        Result<
            (
                crate::scalar::PreparedExpressions<ScalarExpr>,
                crate::SharedExpressionEvaluator<'a>,
            ),
            String,
        >,
    >,
    pub(super) function_arguments: Option<super::function_source::FunctionArguments>,
    pub(super) routine_descriptions:
        uqa_sql::routines::invocation::descriptions::RoutineCallDescriptions,
    pub(super) expression_runtime: std::sync::OnceLock<
        std::sync::Arc<dyn crate::query::set_projection::SetFunctionRuntime + 'a>,
    >,
    pub(super) function_group: super::function_source::PreparedFunctionGroup,
    pub(super) params: &'a [SQLParam],
    pub(super) ctes: CteScope<S>,
    /// Calling join row followed by any enclosing-query values. Only the join's own row changes between calls.
    pub(super) input_schema: crate::RowSchema,
    pub(super) right_schema: crate::RowSchema,
    pub(super) pinned_right: Option<crate::OwnedPhysicalRow>,
    pub(super) prepared_right: Option<Box<dyn crate::PhysicalOperator + 'a>>,
    pub(super) runtime_columns: bool,
}

impl<'a, S: Clone + Send + Sync + 'static> QueryLateralSource<'a, S> {
    fn expression_runtime(
        &self,
    ) -> Result<std::sync::Arc<dyn crate::query::set_projection::SetFunctionRuntime + 'a>, SQLError>
    {
        if let Some(saved) = self.expression_runtime.get() {
            if saved.routine_description_scope().is_some() {
                return Ok(std::sync::Arc::clone(saved));
            }
        }
        let hook = self.context.relational.expression_scope(&self.ctes)?;
        if hook.routine_description_scope().is_some() {
            let _ = self.expression_runtime.set(std::sync::Arc::clone(&hook));
        }
        Ok(hook)
    }
    fn function_rows(
        &self,
        left_row: &crate::OwnedPhysicalRow,
    ) -> crate::ExecResult<Option<crate::LateralRows<'a>>> {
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
        } = &*self.right
        else {
            return Ok(None);
        };
        let hook = self.expression_runtime()?;
        let resources = self.context.ctes.production_resources()?;
        let control = resources.control();
        let retained_function = binding
            .as_ref()
            .filter(|binding| !binding.builtin && left_row.schema == self.input_schema)
            .and_then(|binding| {
                let scope = hook.routine_description_scope()?;
                self.routine_descriptions.get(binding, &scope)?.function()
            });
        let resolved = if retained_function.is_some() {
            None
        } else {
            resolve_user_table_function_with_control(
                TableFunctionAnalysis {
                    routines: self.context.relational.catalog,
                    types: hook.as_ref(),
                },
                name,
                binding.as_ref(),
                args,
                &left_row.schema,
                self.params,
                &control,
            )?
        };
        let selected_binding = resolved
            .as_ref()
            .map(|resolved| &*resolved.binding)
            .or(binding.as_ref());
        // A successful fixed-source validation precedes publication of this
        // call's description. Explicit record definitions retain live lookup.
        if retained_function.is_none() || !column_types.is_empty() {
            validate_table_function_column_definition_with_control(
                self.context.relational.catalog,
                uqa_sql::semantics::ColumnDefinitionRequest {
                    name,
                    binding: binding.as_ref(),
                    user_function: retained_function
                        .as_deref()
                        .or_else(|| resolved.as_ref().map(|resolved| resolved.function.as_ref()))
                        .map(|function| &**function),
                    user_invocation: selected_binding
                        .and_then(|binding| binding.invocation.as_deref()),
                    args,
                    declared_types: column_types,
                    column_names: column_aliases,
                },
                &left_row.schema,
                self.params,
                hook.as_ref(),
                &control,
            )?;
        }
        let call = TableFunctionCall {
            name,
            binding: selected_binding,
            output_name,
            relations: relations.as_ref(),
            args: self
                .function_arguments
                .as_deref()
                .expect("lateral function arguments are prepared"),
            function_states: self
                .function_arguments
                .as_ref()
                .map(crate::scalar::PreparedExpressions::calls),
            routine_descriptions: Some(&self.routine_descriptions),
            alias: alias.as_deref(),
            column_aliases,
            ordinality: *ordinality,
            column_types,
        };
        let output =
            hook.table_function_rows_with_control(call, self.params, Some(left_row), &control)?;
        self.table_rows(name, alias.as_deref().unwrap_or(output_name), output)
            .map(Some)
    }

    fn table_rows(
        &self,
        name: &str,
        qualifier: &str,
        mut output: crate::query::table_functions::RetainedTableFunctionRows,
    ) -> crate::ExecResult<crate::LateralRows<'a>> {
        let schema = self.right_schema.clone();
        if self.runtime_columns
            && (output.columns.len() != schema.len()
                || output
                    .columns
                    .iter()
                    .enumerate()
                    .any(|(position, name)| schema.public_name(position) != Some(name.as_str())))
        {
            return Err(output
                .rows
                .fail(SQLError::TypeMismatch(format!(
                    "lateral table function `{name}` changed its result columns"
                )))
                .into());
        }
        let slots = if schema.is_identity_layout() {
            None
        } else {
            let positional = crate::RowSchema::with_qualified_types(
                qualifier,
                (0..schema.len())
                    .map(|position| schema.public_name(position).unwrap().to_string())
                    .collect(),
                schema.column_types().to_vec(),
            );
            row_slots(&positional, &schema).map_err(|error| output.rows.fail(error))?
        };
        Ok(output
            .into_rows(schema.len(), "lateral table function")?
            .map_rows(move |row| {
                let row = match &slots {
                    Some(slots) => row.project_slots(slots),
                    None => row,
                };
                Ok(crate::OwnedPhysicalRow::new(schema.clone(), row))
            }))
    }
}

impl<'a, S: Clone + Send + Sync + 'static> crate::LateralSource<'a> for QueryLateralSource<'a, S> {
    fn admits(&mut self, right: &crate::OwnedPhysicalRow) -> crate::ExecResult<bool> {
        let Some(filter) = self.right_filter.as_ref() else {
            return Ok(true);
        };
        let (predicate, evaluator) = filter.as_ref().map_err(|column| {
            crate::ExecError::SQL(SQLError::Internal(format!(
                "a predicate placed on a lateral relation reads {column}, which the relation does not produce"
            )))
        })?;
        Ok(uqa_sql::expr::truthy(
            &evaluator.evaluate_physical_with_function_states(
                predicate,
                &right.schema,
                &right.row,
                predicate.calls(),
            )?,
        )?)
    }

    fn rows_for(
        &mut self,
        left_row: &crate::OwnedPhysicalRow,
    ) -> crate::ExecResult<crate::LateralRows<'a>> {
        if let Some(operator) = self.prepared_right.take() {
            return crate::physical::demand::OperatorRows::open(operator)
                .map(crate::SQLRowStream::from_source);
        }
        if let Some(row) = self.pinned_right.as_ref() {
            return Ok(self.context.scans.runtime.diagnostics.observe_rows(
                crate::SQLRowStream::new(std::iter::once(Ok(row.clone()))),
                "Lateral Retained Rows Scan",
            )?);
        }
        let combined;
        let left_row = if let Some(outer) = self.ctes.row_lock_outer_row() {
            combined = crate::OwnedPhysicalRow::new(
                self.input_schema.clone(),
                crate::PhysicalRow::concat_left_owned(left_row.row.clone(), &outer.row),
            );
            &combined
        } else {
            left_row
        };
        if let Some(rows) = self.function_rows(left_row)? {
            return Ok(self
                .context
                .scans
                .runtime
                .diagnostics
                .observe_rows(rows, "Lateral Function Scan")?);
        }
        let group_runtime = matches!(*self.right, SourcePlan::FunctionGroup { .. })
            .then(|| self.expression_runtime())
            .transpose()?
            .filter(|runtime| runtime.routine_description_scope().is_some());
        let operator = if let Some(runtime) = group_runtime {
            let input = self.function_group.operator(
                &self.context,
                &self.right,
                self.params,
                &self.ctes,
                &runtime,
                left_row,
            )?;
            self.context
                .scans
                .runtime
                .diagnostics
                .observe(input, "Lateral Function Group Scan")?
        } else {
            let resources = self.context.ctes.production_resources()?;
            let mut scoped_ctes = self.ctes.copy_with_control(&resources.control())?;
            let filters = if let Some(key) = &self.index_key {
                let Some(value) = left_row
                    .positional_column(key.outer_position)
                    .filter(|value| **value != uqa_core::Value::Null)
                else {
                    return Ok(crate::SQLRowStream::new(std::iter::empty()));
                };
                Some(key.filter(value, &resources.control())?)
            } else {
                scoped_ctes.set_row_lock_outer_row(left_row.clone());
                None
            };
            build_join_operator_with_ctes(
                &self.context,
                &self.right,
                self.params,
                &mut scoped_ctes,
                None,
                filters.as_ref(),
            )?
        };
        let schema = self.right_schema.clone();
        let (operator, slots) =
            crate::physical::construction::OperatorBuild::run(operator, |input| {
                if self.runtime_columns
                    && (input.row_schema().len() != schema.len()
                        || (0..schema.len()).any(|position| {
                            input.row_schema().public_name(position) != schema.public_name(position)
                        }))
                {
                    return Err(SQLError::TypeMismatch(
                        "lateral source changed its result columns".into(),
                    ));
                }
                row_slots(input.row_schema(), &schema)
            })?;
        let rows = crate::physical::demand::OperatorRows::open(operator)?;
        Ok(crate::SQLRowStream::from_source(rows).map_rows(move |row| {
            let row = match &slots {
                Some(slots) => row.row.project_slots(slots),
                None => row.row,
            };
            Ok(crate::OwnedPhysicalRow::new(schema.clone(), row))
        }))
    }

    fn matches(&mut self, joined: &crate::OwnedPhysicalRow) -> crate::ExecResult<bool> {
        let Some((filter, evaluator)) = self.on.as_ref() else {
            return Ok(true);
        };
        Ok(uqa_sql::expr::truthy(
            &evaluator.evaluate_physical_with_function_states(
                filter,
                &joined.schema,
                &joined.row,
                filter.calls(),
            )?,
        )?)
    }

    fn close(&mut self) -> crate::ExecResult<()> {
        self.prepared_right
            .take()
            .map_or(Ok(()), |mut input| input.close())
    }
}

/// Bind the complete physical layout once per invocation, keeping the direct
/// row transfer when both inputs already use the same slot positions.
fn row_slots(
    input: &crate::RowSchema,
    output: &crate::RowSchema,
) -> Result<Option<Vec<usize>>, SQLError> {
    if input.has_same_physical_layout(output) {
        return Ok(None);
    }
    let slots = input
        .relayout_slots(output)
        .map_err(|error| crate::physical::physical_exec_error(error.into()))?;
    if slots.len() == input.physical_width() && slots.iter().copied().eq(0..slots.len()) {
        Ok(None)
    } else {
        Ok(Some(slots))
    }
}
