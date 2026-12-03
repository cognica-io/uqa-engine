//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Expression-evaluation and row-predicate seams.

use super::{
    eval_scalar, Arc, ExecResult, RowSchema, SQLParam, ScalarEvalContext, ScalarExpr, Value,
};
use crate::RowSchemaExecution;
use uqa_sql::ast::ColumnType;
use uqa_sql::expr::RowLookup;
use uqa_sql::SQLError;

use crate::PhysicalRow;

pub trait ExpressionEvaluator: Send + Sync {
    fn evaluate(&self, expression: &ScalarExpr, row: &dyn RowLookup) -> ExecResult<Value>;

    /// Borrow the same retained enum catalog used while evaluating expressions.
    fn enum_labels(&self) -> Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog> {
        None
    }

    fn evaluate_physical(
        &self,
        expression: &ScalarExpr,
        schema: &RowSchema,
        row: &PhysicalRow,
    ) -> ExecResult<Value> {
        self.evaluate(expression, &schema.view(row))
    }

    /// Evaluate a prepared physical expression with its execution-owned function state.
    fn evaluate_physical_with_function_states(
        &self,
        expression: &ScalarExpr,
        schema: &RowSchema,
        row: &PhysicalRow,
        _states: &crate::scalar::FunctionCallStates,
    ) -> ExecResult<Value> {
        self.evaluate_physical(expression, schema, row)
    }

    /// Bound SQL parameters used by static type resolution. Implementations
    /// that do not evaluate parameters may keep the empty default.
    fn parameters(&self) -> &[SQLParam] {
        &[]
    }

    fn expression_type(
        &self,
        expression: &ScalarExpr,
        schema: &RowSchema,
    ) -> Result<Option<ColumnType>, SQLError> {
        crate::scalar_type(expression, schema, self.parameters())
    }

    /// Bind overloads and common-type coercions while this evaluator's declared-type context is still available.
    fn bind_type_introspection(&self, expression: ScalarExpr, schema: &RowSchema) -> ScalarExpr {
        crate::bind_type_introspection(expression, schema, self.parameters())
    }

    /// Preserve independent scalar constructor owners while binding executable type introspection.
    fn bind_type_introspection_owned(
        &self,
        expression: uqa_sql::plan::OwnedScalarExpr,
        schema: &RowSchema,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_sql::plan::OwnedScalarExpr, SQLError> {
        uqa_sql::bind_type_introspection_owned(expression, schema, self.parameters(), None, control)
    }

    fn expression_type_with_control(
        &self,
        expression: &ScalarExpr,
        schema: &RowSchema,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<ColumnType>>, SQLError> {
        uqa_sql::scalar_type_with_control(expression, schema, self.parameters(), control)
    }

    fn star_column_visible(&self, _column: &str) -> bool {
        true
    }

    /// Decide wildcard visibility from the bound logical attribute rather
    /// than its possibly colliding SQL label.
    fn star_position_visible(&self, schema: &RowSchema, position: usize) -> bool {
        schema.wildcard_position_visible(position)
            && schema
                .columns()
                .get(position)
                .is_none_or(|column| self.star_column_visible(column))
    }

    fn project_star(&self, row: &dyn RowLookup) -> ExecResult<Vec<(String, Value)>> {
        let mut output = Vec::new();
        row.visit_columns(&mut |column, value| {
            if self.star_column_visible(column) {
                output.push((column.to_string(), value.clone()));
            }
        });
        Ok(output)
    }
}

pub type SharedExpressionEvaluator<'a> = Arc<dyn ExpressionEvaluator + 'a>;

impl dyn ExpressionEvaluator + '_ {
    /// Output metadata may have an unknown type until evaluation. Cancellation and resource exhaustion still end construction.
    pub(crate) fn projection_type_with_control(
        &self,
        expression: &ScalarExpr,
        input: &RowSchema,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<ColumnType>>, SQLError> {
        match self.expression_type_with_control(expression, input, control) {
            Err(error) if !matches!(error.sqlstate(), Some("53200" | "57014")) => Ok(None),
            result => result,
        }
    }
}

pub trait RowPredicate: Send + Sync {
    fn keep_physical(&self, schema: &RowSchema, row: &PhysicalRow) -> ExecResult<bool>;
}

pub type SharedRowPredicate<'a> = Arc<dyn RowPredicate + 'a>;

pub(crate) struct DefaultExpressionEvaluator {
    params: Vec<SQLParam>,
}

impl DefaultExpressionEvaluator {
    pub(crate) fn shared(params: Vec<SQLParam>) -> SharedExpressionEvaluator<'static> {
        Arc::new(Self { params })
    }
}

impl ExpressionEvaluator for DefaultExpressionEvaluator {
    fn evaluate(&self, expression: &ScalarExpr, row: &dyn RowLookup) -> ExecResult<Value> {
        let context = ScalarEvalContext::from_row_lookup(row, &self.params);
        Ok(eval_scalar(expression, &context)?)
    }

    fn evaluate_physical(
        &self,
        expression: &ScalarExpr,
        schema: &RowSchema,
        row: &PhysicalRow,
    ) -> ExecResult<Value> {
        let view = schema.view(row);
        let context =
            ScalarEvalContext::from_row_lookup(&view, &self.params).with_row_schema(schema);
        Ok(eval_scalar(expression, &context)?)
    }

    fn parameters(&self) -> &[SQLParam] {
        &self.params
    }

    fn evaluate_physical_with_function_states(
        &self,
        expression: &ScalarExpr,
        schema: &RowSchema,
        row: &PhysicalRow,
        states: &crate::scalar::FunctionCallStates,
    ) -> ExecResult<Value> {
        let view = schema.view(row);
        let context = ScalarEvalContext::from_row_lookup(&view, &self.params)
            .with_row_schema(schema)
            .with_function_states(states);
        Ok(eval_scalar(expression, &context)?)
    }
}
