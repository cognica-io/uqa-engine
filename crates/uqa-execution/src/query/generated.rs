//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical/logical row conversion for `PostgreSQL` generated columns.

use uqa_core::{
    memory::{MemoryBudget, MemoryReservation, Produced, ProductionControl},
    CancellationToken,
};
use uqa_sql::ast::{ColumnDef, GeneratedColumnKind};
use uqa_sql::{
    expr::RowLookup,
    schema::{ColumnTypeSchema, ScalarTypeSchema},
    SQLError,
};
use uqa_storage::document_store::Document;

mod catalog;
pub use catalog::{GeneratedCatalog, GeneratedColumnCatalog, TextSearchSource};

pub fn materialize_virtual_generated_columns(
    catalog: &dyn GeneratedColumnCatalog,
    columns: &[ColumnDef],
    document: &mut Document,
) -> Result<(), SQLError> {
    materialize_matching_virtual_generated_columns(catalog, columns, document, |_| true)
}

pub fn materialize_selected_virtual_generated_columns(
    catalog: &dyn GeneratedColumnCatalog,
    columns: &[ColumnDef],
    document: &mut Document,
    selected: &std::collections::BTreeSet<String>,
) -> Result<(), SQLError> {
    materialize_matching_virtual_generated_columns(catalog, columns, document, |name| {
        selected.contains(name)
    })
}

pub fn materialize_projected_virtual_generated_columns(
    catalog: &dyn GeneratedColumnCatalog,
    columns: &[ColumnDef],
    document: &mut Document,
    projection: &[String],
) -> Result<(), SQLError> {
    materialize_matching_virtual_generated_columns(catalog, columns, document, |name| {
        projection.iter().any(|projected| projected == name)
    })
}

pub fn materialize_missing_generated_columns(
    catalog: &dyn GeneratedColumnCatalog,
    columns: &[ColumnDef],
    document: &mut Document,
) -> Result<(), SQLError> {
    materialize_matching_missing_generated_columns(catalog, columns, document, None)
}

/// The original allowance and cancellation scopes follow generated expression preparation and value production; schema and row lookups borrow their existing owners.
pub(crate) struct GeneratedControl<'a> {
    pub(crate) budget: &'a MemoryBudget,
    pub(crate) original: &'a CancellationToken,
    pub(crate) invoking: &'a CancellationToken,
}

impl GeneratedControl<'_> {
    fn production(&self) -> ProductionControl<'_> {
        ProductionControl::new(self.budget, self.original, self.invoking)
    }
}

pub(crate) fn materialize_missing_generated_columns_with_control(
    catalog: &dyn GeneratedColumnCatalog,
    columns: &[ColumnDef],
    document: &mut Document,
    memory: &mut MemoryReservation,
    control: &GeneratedControl<'_>,
) -> Result<(), SQLError> {
    assert!(control.budget.shares_allowance(memory.budget()));
    materialize_matching_missing_generated_columns(
        catalog,
        columns,
        document,
        Some((control, memory)),
    )
}

fn materialize_matching_missing_generated_columns(
    catalog: &dyn GeneratedColumnCatalog,
    columns: &[ColumnDef],
    document: &mut Document,
    mut retained: Option<(&GeneratedControl<'_>, &mut MemoryReservation)>,
) -> Result<(), SQLError> {
    let production = retained
        .as_ref()
        .map_or_else(ProductionControl::uncontrolled, |(control, _)| {
            control.production()
        });
    production.check()?;
    let schema = ColumnTypeSchema::new(columns);
    for column in columns {
        production.check()?;
        let Some(generated) = column.generated.as_ref() else {
            continue;
        };
        if document.contains_key(&column.name) {
            continue;
        }
        let value = if let Some((control, _)) = &retained {
            let expression = prepare_generated_column_with_control(&schema, generated, control)?;
            let source =
                uqa_sql::scalar_type_with_control(&expression.scalar, &schema, &[], &production)?;
            let value = evaluate_generated_expression_with_control(
                catalog,
                &expression.scalar,
                document,
                &production,
            )?;
            uqa_sql::assignment::conversion::convert_value_to_column_type_from_with_control(
                value,
                &column.ty,
                source.as_deref(),
                &production,
            )?
        } else {
            let (value, source) = evaluate_generated_column(catalog, &schema, generated, document)?;
            production.finish(
                uqa_sql::assignment::conversion::convert_value_to_column_type_from(
                    value,
                    &column.ty,
                    source.as_ref(),
                )?,
                None,
            )?
        };
        let name = production.copy_text(&column.name)?;
        let entry_memory = production.reserve(size_of::<(String, uqa_core::Value)>())?;
        let (value, value_memory) = value.into_parts();
        let (name, name_memory) = name.into_parts();
        let entry = production.finish(
            (name, value),
            production.combine(entry_memory, production.combine(value_memory, name_memory)),
        )?;
        let ((name, value), entry_memory) = entry.into_parts();
        match (&mut retained, entry_memory) {
            (Some((_, memory)), Some(entry_memory)) => memory.absorb(entry_memory),
            (None, None) => (),
            _ => unreachable!("generated field ownership matches its production control"),
        }
        document.insert(name, value);
    }
    production.check()?;
    Ok(())
}

fn materialize_matching_virtual_generated_columns(
    catalog: &dyn GeneratedColumnCatalog,
    columns: &[ColumnDef],
    document: &mut Document,
    mut selected: impl FnMut(&str) -> bool,
) -> Result<(), SQLError> {
    let schema = ColumnTypeSchema::new(columns);
    for (column, generated) in virtual_columns(columns) {
        if selected(&column.name) {
            let value = virtual_value(catalog, &schema, column, generated, document)?;
            document.insert(column.name.clone(), value);
        }
    }
    Ok(())
}

fn virtual_columns(
    columns: &[ColumnDef],
) -> impl Iterator<Item = (&ColumnDef, &uqa_sql::ast::GeneratedColumn)> {
    columns.iter().filter_map(|column| {
        let generated = column.generated.as_ref()?;
        (generated.kind == GeneratedColumnKind::Virtual).then_some((column, generated))
    })
}

fn virtual_value(
    catalog: &dyn GeneratedColumnCatalog,
    schema: &dyn ScalarTypeSchema,
    column: &ColumnDef,
    generated: &uqa_sql::ast::GeneratedColumn,
    document: &Document,
) -> Result<uqa_core::Value, SQLError> {
    let (value, source) = evaluate_generated_column(catalog, schema, generated, document)?;
    uqa_sql::assignment::conversion::convert_value_to_column_type_from(
        value,
        &column.ty,
        source.as_ref(),
    )
}

/// Text publication borrows the stored row. Only expressions for registered fields are evaluated, including when the row has no materialized virtual values.
pub fn indexed_text_fields(
    catalog: &dyn GeneratedColumnCatalog,
    columns: &[ColumnDef],
    document: &Document,
    fields: &[String],
) -> Result<std::collections::BTreeMap<String, String>, SQLError> {
    use uqa_core::Value;
    let mut result = std::collections::BTreeMap::new();
    if fields.is_empty() {
        return Ok(result);
    }
    for name in fields {
        if let Some(Value::Str(text)) = document.get(name) {
            result.insert(name.clone(), text.clone());
        }
    }
    let schema = ColumnTypeSchema::new(columns);
    for (column, generated) in virtual_columns(columns) {
        if fields.contains(&column.name) {
            if let Value::Str(text) = virtual_value(catalog, &schema, column, generated, document)?
            {
                result.insert(column.name.clone(), text);
            } else {
                result.remove(&column.name);
            }
        }
    }
    Ok(result)
}

fn evaluate_generated_column(
    catalog: &dyn GeneratedColumnCatalog,
    schema: &dyn ScalarTypeSchema,
    generated: &uqa_sql::ast::GeneratedColumn,
    document: &Document,
) -> Result<(uqa_core::Value, Option<uqa_sql::ColumnType>), SQLError> {
    let expression = prepare_generated_column(schema, generated)?;
    let source = uqa_sql::scalar_type(&expression, schema, &[])?;
    let value = evaluate_generated_expression_with_control(
        catalog,
        &expression,
        document,
        &ProductionControl::uncontrolled(),
    )?;
    Ok((
        value.into_uncontrolled().expect("ordinary generated value"),
        source,
    ))
}

pub(crate) fn prepare_generated_column(
    schema: &dyn ScalarTypeSchema,
    generated: &uqa_sql::ast::GeneratedColumn,
) -> Result<crate::ScalarExpr, SQLError> {
    let mut expression = uqa_sql::plan::ExpressionPlan::lower((*generated.expression).clone());
    if !expression.subqueries.is_empty() {
        return Err(SQLError::Internal(
            "validated generated expression contains a subquery".into(),
        ));
    }
    expression.scalar = crate::bind_type_introspection(expression.scalar, schema, &[]);
    Ok(expression.scalar)
}

/// Keep every lowered and bound expression allocation through evaluation; evaluated values have their own result owner.
pub(crate) struct GeneratedExpression {
    pub(crate) scalar: crate::ScalarExpr,
    _preparation_memory: MemoryReservation,
}

pub(crate) fn prepare_generated_column_with_control(
    schema: &dyn ScalarTypeSchema,
    generated: &uqa_sql::ast::GeneratedColumn,
    control: &GeneratedControl<'_>,
) -> Result<GeneratedExpression, SQLError> {
    let lowered = uqa_sql::plan::ExpressionPlan::lower_column_budgeted(
        &generated.expression,
        control.budget,
        control.original,
        control.invoking,
    )?;
    let prepared = uqa_sql::bind_type_introspection_with_control(
        lowered.into(),
        schema,
        &[],
        &ProductionControl::new(control.budget, control.original, control.invoking),
    )?
    .into_budgeted()
    .expect("controlled generated preparation retains its allowance");
    let (scalar, memory) = prepared.into_parts();
    Ok(GeneratedExpression {
        scalar,
        _preparation_memory: memory,
    })
}

pub(crate) fn evaluate_generated_expression_with_control(
    catalog: &dyn GeneratedColumnCatalog,
    expression: &crate::ScalarExpr,
    row: &dyn RowLookup,
    control: &ProductionControl<'_>,
) -> Result<Produced<uqa_core::Value>, SQLError> {
    let hooks = catalog::GeneratedCalls(catalog);
    let context = crate::ScalarEvalContext::from_row_lookup(row, &[]).with_function_hook(&hooks);
    crate::scalar::eval_scalar_with_control(expression, &context, control)
}

pub fn strip_virtual_generated_columns(columns: &[ColumnDef], document: &mut Document) {
    for (column, _) in virtual_columns(columns) {
        document.remove(&column.name);
    }
}

pub fn projection_contains_virtual_generated_column(
    columns: &[ColumnDef],
    projection: &[String],
) -> bool {
    virtual_columns(columns).any(|(column, _)| projection.contains(&column.name))
}

#[cfg(test)]
mod tests;
