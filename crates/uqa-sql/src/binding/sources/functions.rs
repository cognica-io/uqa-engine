//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! FROM result descriptors admit names, selected types and immutable schema storage before allocation.

use crate::{
    ast::{FunctionBinding, OperatorJoinRelations},
    binding::SchemaScope,
    plan::{QueryPlan, SourcePlan},
    routines::RoutineResolution,
    semantics::{ControlledUserTableFunction, SelectedTableFunction, TableFunctionTypeRequest},
    type_resolution::FunctionTypeResolver,
    RowSchema, SQLError, SQLParam, ScalarExpr,
};
use uqa_core::memory::{Produced, ProductionVec};

mod result;
pub use result::bind_table_function_result_schema;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
struct FunctionSource<'a> {
    name: &'a crate::ast::CallName,
    binding: Option<&'a FunctionBinding>,
    output_name: &'a str,
    relations: &'a Option<OperatorJoinRelations>,
    args: &'a [ScalarExpr],
    alias: &'a Option<String>,
    column_aliases: &'a [String],
    ordinality: &'a bool,
    column_types: &'a [String],
}
impl<'a> FunctionSource<'a> {
    fn new(source: &'a SourcePlan) -> Self {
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
        } = source
        else {
            unreachable!("function source")
        };
        Self {
            name,
            binding: binding.as_ref(),
            output_name,
            relations,
            args,
            alias,
            column_aliases,
            ordinality,
            column_types,
        }
    }
}
struct FunctionInputs<'a> {
    input: &'a RowSchema,
    subqueries: &'a [QueryPlan],
    params: &'a [SQLParam],
    type_resolver: &'a dyn FunctionTypeResolver,
}

impl SchemaScope {
    pub(in crate::binding) fn bind_function_source(
        &mut self,
        routines: &dyn RoutineResolution,
        source: &SourcePlan,
        subqueries: &[QueryPlan],
        params: &[SQLParam],
        outer: Option<&RowSchema>,
    ) -> Result<RowSchema, SQLError> {
        let source = FunctionSource::new(source);
        let FunctionSource {
            name,
            relations,
            args,
            ..
        } = source;
        let resources = self.production.clone();
        let control = resources.control();
        let lower = crate::semantics::builtin_function_dispatch_name_with_control(name, &control)?;
        let operator_join = crate::registry::is_operator_join_table_function(&lower);
        let operator_inputs = operator_join
            .then(|| {
                super::super::catalog_sources::operator_join_relation_schemas_with_control(
                    &self.catalog,
                    &self.resolution,
                    relations.as_ref(),
                    &control,
                )
            })
            .transpose()?;
        let input = match outer {
            Some(outer) => outer.clone(),
            None => RowSchema::empty_with_control(&control)?,
        };
        let type_resolver = self.query_function_type_resolver_for_subqueries(
            routines, args, &input, subqueries, params,
        )?;
        let context = FunctionInputs {
            input: &input,
            subqueries,
            params,
            type_resolver: &type_resolver,
        };
        let selected = self
            .bind_function_call(routines, source, &context, operator_inputs.as_ref())
            .map_err(|error| error.at_position(name.position()))?;
        let (binding, user_function) = match &selected {
            Some(SelectedTableFunction::Builtin(binding)) => (Some(&**binding), None),
            Some(SelectedTableFunction::User(user)) => (Some(&*user.binding), Some(user)),
            None => (source.binding, None),
        };
        let source = FunctionSource { binding, ..source };
        self.validate_function_result(routines, source, &context, user_function)?;
        let (columns, declared_host_columns) =
            self.function_result_columns(routines, source, user_function)?;
        self.function_result_schema(
            routines,
            source,
            &context,
            user_function,
            &columns,
            declared_host_columns,
        )
    }

    fn bind_function_call(
        &mut self,
        routines: &dyn RoutineResolution,
        source: FunctionSource<'_>,
        context: &FunctionInputs<'_>,
        operator_inputs: Option<&(RowSchema, RowSchema)>,
    ) -> Result<Option<SelectedTableFunction>, SQLError> {
        let FunctionSource {
            name,
            binding,
            args,
            ..
        } = source;
        let FunctionInputs {
            input,
            subqueries,
            params,
            type_resolver,
        } = *context;
        let resources = self.production.clone();
        let control = resources.control();
        let selected = if let Some((left, right)) = operator_inputs {
            if self.validate_references {
                let constant = RowSchema::empty_with_control(&control)?;
                for (position, argument) in args.iter().enumerate() {
                    let schema = match position {
                        0 => left,
                        1 => right,
                        _ => &constant,
                    };
                    self.validate_expression_references(
                        routines, argument, schema, None, subqueries, params,
                    )?;
                }
            }
            None
        } else if self.validate_references {
            self.validate_table_function_source(
                routines,
                crate::binding::analysis::TableFunctionSourceValidation {
                    name,
                    binding,
                    args,
                    subqueries,
                    input,
                    params,
                },
            )?
        } else {
            crate::semantics::resolve_table_function_with_control(
                crate::semantics::TableFunctionAnalysis {
                    routines,
                    types: type_resolver,
                },
                name,
                binding,
                args,
                input,
                params,
                &control,
            )?
        };
        Ok(selected)
    }

    fn validate_function_result(
        &mut self,
        routines: &dyn RoutineResolution,
        source: FunctionSource<'_>,
        context: &FunctionInputs<'_>,
        user_function: Option<&ControlledUserTableFunction>,
    ) -> Result<(), SQLError> {
        let FunctionSource {
            name,
            binding,
            args,
            column_types,
            column_aliases,
            ..
        } = source;
        let FunctionInputs {
            input,
            params,
            type_resolver,
            ..
        } = *context;
        let resources = self.production.clone();
        let control = resources.control();
        crate::semantics::validate_table_function_column_definition_with_control(
            routines,
            crate::semantics::ColumnDefinitionRequest {
                name,
                binding,
                user_function: user_function.as_ref().map(|resolved| &**resolved.function),
                user_invocation: user_function
                    .as_ref()
                    .and_then(|resolved| resolved.binding.invocation.as_deref()),
                args,
                declared_types: column_types,
                column_names: column_aliases,
            },
            input,
            params,
            type_resolver,
            &control,
        )?;
        if let Some(function) = &user_function {
            self.record_routine_dependency(&function.binding)?;
        }
        Ok(())
    }

    fn function_result_columns(
        &self,
        routines: &dyn RoutineResolution,
        source: FunctionSource<'_>,
        user_function: Option<&ControlledUserTableFunction>,
    ) -> Result<(Produced<Vec<String>>, bool), SQLError> {
        let FunctionSource {
            name,
            binding,
            output_name,
            alias,
            column_aliases,
            ordinality,
            args,
            ..
        } = source;
        let resources = self.production.clone();
        let control = resources.control();
        if let Some(bound) = binding.and_then(FunctionBinding::model_scan) {
            let model = routines.model_signature(
                crate::catalog::extensions::ScanRequest::Bound(bound),
                &control,
            )?;
            crate::semantics::validate_table_function_alias_count_with_control(
                alias.as_deref().unwrap_or(output_name),
                model.columns.len() + usize::from(*ordinality),
                column_aliases.len(),
                &control,
            )?;
            let columns = crate::semantics::apply_table_function_aliases_with_control(
                &model.columns,
                column_aliases,
                *ordinality,
                &control,
            )?;
            return Ok((columns, false));
        }
        let registered_columns = registered_columns(routines, user_function, name, &control)?;
        let declared_host_columns = registered_columns.is_some();
        let catalog_columns = if !self.validate_references && binding.is_none() {
            super::super::catalog_sources::user_function_output_columns_with_control(
                self.catalog.as_ref(),
                &self.resolution,
                name,
                &control,
            )?
        } else {
            None
        };
        let columns = if let Some(resolved) = &user_function {
            crate::semantics::user_table_function_columns_with_control(
                routines,
                &resolved.function,
                resolved.binding.invocation.as_deref(),
                output_name,
                alias.as_deref(),
                column_aliases,
                *ordinality,
                &control,
            )?
        } else if let Some(columns) = crate::semantics::element_columns_with_control(
            routines.composite_types(),
            binding,
            column_aliases,
            !source.column_types.is_empty(),
            *ordinality,
            &control,
        )? {
            columns
        } else {
            match registered_columns.or(catalog_columns) {
                Some(columns) => crate::semantics::apply_table_function_aliases_with_control(
                    &columns,
                    column_aliases,
                    *ordinality,
                    &control,
                )?,
                None => crate::semantics::bound_table_function_empty_schema_with_control(
                    name,
                    binding,
                    output_name,
                    alias.as_deref(),
                    column_aliases,
                    args.len(),
                    *ordinality,
                    &control,
                )?,
            }
        };
        crate::semantics::validate_table_function_alias_count_with_control(
            alias.as_deref().unwrap_or(output_name),
            columns.len(),
            column_aliases.len(),
            &control,
        )?;
        Ok((columns, declared_host_columns))
    }

    fn function_result_schema(
        &mut self,
        routines: &dyn RoutineResolution,
        source: FunctionSource<'_>,
        context: &FunctionInputs<'_>,
        user_function: Option<&ControlledUserTableFunction>,
        columns: &[String],
        declared_host_columns: bool,
    ) -> Result<RowSchema, SQLError> {
        let FunctionSource {
            name,
            binding,
            args,
            column_types,
            ordinality,
            alias,
            output_name,
            ..
        } = source;
        let qualifier = alias.as_deref().unwrap_or(output_name);
        let schema = self.table_function_result(
            routines,
            TableFunctionTypeRequest {
                name,
                binding,
                args,
                user_function: user_function.map(|resolved| &**resolved.function),
                user_invocation: user_function
                    .and_then(|resolved| resolved.binding.invocation.as_deref()),
                declared_types: column_types,
                columns,
                ordinality: *ordinality,
            },
            context,
            Some(qualifier),
        )?;
        let resources = self.production.clone();
        let control = resources.control();
        Ok(
            if user_function.is_none()
                && !declared_host_columns
                && column_types.is_empty()
                && routines.has_registered_table_function_with_control(name, &control)?
            {
                RowSchema::with_open_columns_with_control(&schema, Some(qualifier), &control)?
            } else {
                schema
            },
        )
    }

    pub(in crate::binding) fn bind_function_group_source(
        &mut self,
        routines: &dyn RoutineResolution,
        source: &SourcePlan,
        subqueries: &[QueryPlan],
        params: &[SQLParam],
        outer: Option<&RowSchema>,
    ) -> Result<RowSchema, SQLError> {
        let SourcePlan::FunctionGroup {
            functions,
            alias,
            column_aliases,
            ordinality,
        } = source
        else {
            unreachable!("function group")
        };
        let resources = self.production.clone();
        let control = resources.control();
        let first = functions
            .first()
            .ok_or_else(|| SQLError::Internal("ROWS FROM group has no functions".into()))?;
        let mut columns = ProductionVec::new(control);
        let mut fields = ProductionVec::new(control);
        let mut source_type = None;
        let mut open = false;
        for function in functions {
            let member = function.copy_for_execution(&control)?;
            let schema = self.bind_source(routines, &member, subqueries, params, outer)?;
            open |= schema.columns_are_open(None);
            if functions.len() == 1 && !*ordinality {
                use crate::schema::ScalarTypeSchema;
                source_type = schema
                    .whole_row_type(&function.output_name)
                    .map(|ty| ty.clone_with_control(&control))
                    .transpose()?;
            }
            for (position, column) in schema.iter().enumerate() {
                columns.push_produced(
                    control.copy_text(schema.public_name(position).unwrap_or(column))?,
                )?;
            }
            for (position, ty) in schema.column_types().iter().enumerate() {
                let (ty, memory) = if open {
                    (None, control.empty_reservation())
                } else {
                    crate::plan::copy::copy_syntax_with_control(ty, &control)?.into_parts()
                };
                let collation = ty.as_ref().and_then(|_| schema.column_collation(position));
                fields.push_produced(control.finish((ty, collation), memory)?)?;
            }
        }
        if *ordinality {
            columns.push_produced(control.copy_text("ordinality")?)?;
            fields.push_produced(control.finish(
                ((!open).then_some(crate::ColumnType::BigInteger), None),
                control.empty_reservation(),
            )?)?;
        }
        let qualifier = alias.as_deref().unwrap_or(&first.output_name);
        if !open {
            crate::semantics::validate_table_function_alias_count_with_control(
                qualifier,
                columns.len(),
                column_aliases.len(),
                &control,
            )?;
        }
        let schema = RowSchema::with_column_metadata_with_control(
            Some(qualifier),
            columns.iter().zip(fields.iter()).enumerate().map(
                |(position, (name, (ty, collation)))| {
                    (
                        column_aliases.get(position).unwrap_or(name).as_str(),
                        ty.as_ref(),
                        *collation,
                    )
                },
            ),
            &control,
        )?;
        if open {
            RowSchema::with_open_columns_with_control(&schema, Some(qualifier), &control)
        } else if let Some(ty) = source_type {
            schema.with_source_type_with_control(qualifier, &ty, &control)
        } else {
            Ok(schema)
        }
    }
}

fn registered_columns(
    routines: &dyn RoutineResolution,
    user_function: Option<&ControlledUserTableFunction>,
    name: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<Produced<Vec<String>>>, SQLError> {
    let registered_columns = if user_function.is_none() {
        routines.registered_table_function_columns_with_control(name, control)?
    } else {
        None
    };
    if registered_columns
        .as_ref()
        .is_some_and(|columns| columns.is_empty())
    {
        return Err(SQLError::TypeMismatch(
            control
                .format(format_args!("table function `{name}` declares no columns"))?
                .into_parts()
                .0,
        ));
    }
    Ok(registered_columns)
}
