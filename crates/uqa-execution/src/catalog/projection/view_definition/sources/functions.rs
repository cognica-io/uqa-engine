//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Range functions expose the selected result's fields before positional aliases and ordinality are applied.

use super::{quote_ident, relation_alias, Deparser, QueryPlan, SQLError, Scope, SourcePlan};
use uqa_core::memory::ProductionControl;
use uqa_core::RelationIdentity;
use uqa_sql::ast::FunctionBinding;
use uqa_sql::plan::TableFunctionPlan;
use uqa_sql::semantics::{
    apply_table_function_aliases, bound_table_function_empty_schema_with_control,
};

struct RangeFunction<'a> {
    name: &'a str,
    binding: Option<&'a FunctionBinding>,
    output: &'a str,
    arity: usize,
    aliases: &'a [String],
    types: &'a [String],
}

impl<'a> From<&'a TableFunctionPlan> for RangeFunction<'a> {
    fn from(plan: &'a TableFunctionPlan) -> Self {
        Self {
            name: &plan.name,
            binding: plan.binding.as_ref(),
            output: &plan.output_name,
            arity: plan.args.len(),
            aliases: &plan.column_aliases,
            types: &plan.column_types,
        }
    }
}

impl RangeFunction<'_> {
    fn columns(
        &self,
        deparser: &Deparser<'_>,
        alias: Option<&str>,
        ordinality: bool,
    ) -> Result<Vec<String>, SQLError> {
        if !self.types.is_empty() {
            return Ok(apply_table_function_aliases(
                self.aliases.to_vec(),
                &[],
                ordinality,
            ));
        }
        let control = ProductionControl::uncontrolled();
        if let Some(target) = self.binding.and_then(FunctionBinding::model_scan) {
            let (_, _, scan) = deparser.catalog.bound_scan(target)?;
            return Ok(apply_table_function_aliases(
                scan.columns
                    .iter()
                    .map(|field| field.name.clone())
                    .collect(),
                self.aliases,
                ordinality,
            ));
        }
        if let Some(oid) = self
            .binding
            .and_then(FunctionBinding::composite_element_oid)
        {
            let ty = deparser.type_by_oid(oid)?;
            let reference = ty.composite_reference().ok_or_else(|| {
                SQLError::Internal("stored array element has no composite descriptor".into())
            })?;
            return Ok(apply_table_function_aliases(
                Self::attribute_names(deparser, reference)?,
                self.aliases,
                ordinality,
            ));
        }
        if let Some(binding) = self.binding.filter(|binding| binding.object_id.is_some()) {
            let routines = &deparser.catalog.snapshot().definitions.sql_user_functions;
            let routine = uqa_sql::routines::lifecycle::lookup::select_bound_function_with_control(
                routines.values().flat_map(|overloads| overloads.iter()),
                binding,
                &control,
            )?
            .ok_or_else(|| {
                SQLError::Internal(format!(
                    "stored range function {} has no catalog declaration",
                    self.name
                ))
            })?;
            let result = binding
                .invocation
                .as_deref()
                .and_then(|invocation| invocation.return_type.as_deref())
                .unwrap_or_else(|| uqa_sql::routines::declaration::result_type_name(&routine.def));
            let result_type = deparser.resolved_type(result);
            let names = if let Some(reference) = result_type
                .as_ref()
                .and_then(uqa_sql::ColumnType::composite_reference)
            {
                Self::attribute_names(deparser, reference)?
            } else {
                uqa_sql::semantics::user_function_output_columns_for(&routine).unwrap_or_else(
                    || {
                        vec![alias
                            .unwrap_or_else(|| range_output_name(self.name, self.output))
                            .to_owned()]
                    },
                )
            };
            return Ok(apply_table_function_aliases(
                names,
                self.aliases,
                ordinality,
            ));
        }
        Ok(bound_table_function_empty_schema_with_control(
            self.name,
            self.binding,
            range_output_name(self.name, self.output),
            alias,
            self.aliases,
            self.arity,
            ordinality,
            &control,
        )?
        .into_uncontrolled()
        .expect("uncontrolled range-function descriptor"))
    }
    fn attribute_names(
        deparser: &Deparser<'_>,
        reference: &uqa_sql::ast::CompositeTypeReference,
    ) -> Result<Vec<String>, SQLError> {
        Ok(
            if let Some(ty) = deparser.catalog.composite_by_type_oid(reference.oid) {
                ty.live_attributes()
                    .map(|attribute| attribute.name.clone())
                    .collect()
            } else {
                let relation = RelationIdentity::new(&reference.schema, &reference.name);
                deparser.table_columns(&relation.qualified_name(), &Scope::default())?
            },
        )
    }
}

impl Deparser<'_> {
    pub(super) fn range_columns<'a>(
        &self,
        source: &'a SourcePlan,
    ) -> Result<(&'a str, Vec<String>), SQLError> {
        match source {
            SourcePlan::Function {
                name,
                binding,
                output_name,
                args,
                alias,
                column_aliases,
                column_types,
                ordinality,
                ..
            } => {
                let function = RangeFunction {
                    name,
                    binding: binding.as_ref(),
                    output: output_name,
                    arity: args.len(),
                    aliases: column_aliases,
                    types: column_types,
                };
                let columns = function.columns(self, alias.as_deref(), *ordinality)?;
                let qualifier = alias
                    .as_deref()
                    .unwrap_or_else(|| range_output_name(name, output_name));
                Ok((qualifier, columns))
            }
            SourcePlan::FunctionGroup {
                functions,
                alias,
                column_aliases,
                ordinality,
            } => {
                let first = functions
                    .first()
                    .ok_or_else(|| SQLError::Internal("empty range function group".into()))?;
                let mut fields = Vec::new();
                for function in functions {
                    fields.extend(RangeFunction::from(function).columns(self, None, false)?);
                }
                let qualifier = alias
                    .as_deref()
                    .unwrap_or_else(|| range_output_name(&first.name, &first.output_name));
                Ok((
                    qualifier,
                    apply_table_function_aliases(fields, column_aliases, *ordinality),
                ))
            }
            _ => unreachable!("range-function source"),
        }
    }

    pub(super) fn range_source(
        &self,
        source: &SourcePlan,
        scope: &Scope,
        subqueries: &[QueryPlan],
    ) -> Result<String, SQLError> {
        let (qualifier, columns) = self.range_columns(source)?;
        let (mut rendered, ordinality) = match source {
            SourcePlan::Function {
                name,
                binding,
                args,
                column_aliases,
                column_types,
                ordinality,
                ..
            } => {
                let mut call = self.function(name, binding.as_ref(), args, scope, subqueries)?;
                if !column_types.is_empty() {
                    if !ordinality {
                        relation_alias(&mut call, Some(qualifier), &[]);
                        self.column_definitions(&mut call, column_aliases, column_types)?;
                        return Ok(call);
                    }
                    call.push_str(" AS ");
                    self.column_definitions(&mut call, column_aliases, column_types)?;
                    call = format!("ROWS FROM({call})");
                }
                (call, *ordinality)
            }
            SourcePlan::FunctionGroup {
                functions,
                ordinality,
                ..
            } => {
                let calls = functions
                    .iter()
                    .map(|function| {
                        let mut call = self.function(
                            &function.name,
                            function.binding.as_ref(),
                            &function.args,
                            scope,
                            subqueries,
                        )?;
                        if !function.column_types.is_empty() {
                            call.push_str(" AS ");
                            self.column_definitions(
                                &mut call,
                                &function.column_aliases,
                                &function.column_types,
                            )?;
                        }
                        Ok(call)
                    })
                    .collect::<Result<Vec<_>, SQLError>>()?;
                (format!("ROWS FROM({})", calls.join(", ")), *ordinality)
            }
            _ => unreachable!("range-function source"),
        };
        if ordinality {
            rendered.push_str(" WITH ORDINALITY");
        }
        relation_alias(
            &mut rendered,
            Some(qualifier),
            &super::output_aliases(scope, Some(qualifier), &columns),
        );
        Ok(rendered)
    }
    fn column_definitions(
        &self,
        rendered: &mut String,
        columns: &[String],
        types: &[String],
    ) -> Result<(), SQLError> {
        rendered.push('(');
        for (index, (name, ty)) in columns.iter().zip(types).enumerate() {
            if index > 0 {
                rendered.push_str(", ");
            }
            rendered.push_str(&quote_ident(name));
            rendered.push(' ');
            rendered.push_str(&self.type_display(ty)?);
        }
        rendered.push(')');
        Ok(())
    }
}

fn range_output_name<'a>(name: &'a str, output: &'a str) -> &'a str {
    if output.is_empty() {
        name.rsplit('.').next().unwrap_or(name)
    } else {
        output
    }
}
