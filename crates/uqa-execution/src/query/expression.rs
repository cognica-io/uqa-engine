//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Shared expression evaluation for physical filters, projections, and sorts.

use crate::scalar::plan::{eval_physical_scalar, PhysicalEvalContext, QueryExpressionContext};
use crate::{
    ExecResult, ExpressionEvaluator, FunctionTypeResolver, RowSchemaExecution, ScalarExpr,
    SharedExpressionEvaluator,
};
use std::sync::Arc;
use uqa_core::{
    memory::{MemoryReservation, ProductionControl},
    Value,
};
use uqa_sql::{expr::RowLookup, SQLError, SQLParam};

mod outer;
#[cfg(test)]
mod tests;
pub(crate) use outer::with_outer_row_with_control;

/// Scalar execution services that can intercept a function requiring its unevaluated argument expressions.
pub trait ScalarExpressionContext: QueryExpressionContext {
    fn intercept_function(
        &self,
        name: &str,
        args: &[ScalarExpr],
        row: &dyn RowLookup,
        evaluate: &mut dyn FnMut(&ScalarExpr) -> Result<Value, SQLError>,
    ) -> Result<Option<Value>, SQLError>;
}

pub struct ScopedExpressionEvaluator<'a> {
    context: ExpressionContext<'a>,
    params: &'a [SQLParam],
    cancellation: uqa_core::CancellationToken,
    _memory: Option<MemoryReservation>,
}

enum ExpressionContext<'a> {
    Shared(Arc<dyn ScalarExpressionContext + 'a>),
    Borrowed(&'a dyn ScalarExpressionContext),
}
impl<'a> AsRef<dyn ScalarExpressionContext + 'a> for ExpressionContext<'a> {
    fn as_ref(&self) -> &(dyn ScalarExpressionContext + 'a) {
        match self {
            Self::Shared(context) => context.as_ref(),
            Self::Borrowed(context) => *context,
        }
    }
}
impl<'a> std::ops::Deref for ExpressionContext<'a> {
    type Target = dyn ScalarExpressionContext + 'a;
    fn deref(&self) -> &Self::Target {
        self.as_ref()
    }
}

impl<'a> ScopedExpressionEvaluator<'a> {
    pub fn shared(
        context: Arc<dyn ScalarExpressionContext + 'a>,
        params: &'a [SQLParam],
        cancellation: uqa_core::CancellationToken,
    ) -> SharedExpressionEvaluator<'a> {
        Self::shared_with_control(
            context,
            params,
            cancellation,
            &ProductionControl::uncontrolled(),
        )
        .expect("ordinary expression evaluator")
    }

    pub fn shared_with_control(
        context: Arc<dyn ScalarExpressionContext + 'a>,
        params: &'a [SQLParam],
        cancellation: uqa_core::CancellationToken,
        control: &ProductionControl<'_>,
    ) -> Result<SharedExpressionEvaluator<'a>, SQLError> {
        Self::capture(
            ExpressionContext::Shared(context),
            params,
            cancellation,
            control,
        )
    }

    /// A grouping or window evaluator borrows its already retained hook instead of recapturing the same lexical scope.
    pub fn borrowed_with_control(
        context: &'a dyn ScalarExpressionContext,
        params: &'a [SQLParam],
        cancellation: uqa_core::CancellationToken,
        control: &ProductionControl<'_>,
    ) -> Result<SharedExpressionEvaluator<'a>, SQLError> {
        Self::capture(
            ExpressionContext::Borrowed(context),
            params,
            cancellation,
            control,
        )
    }

    fn capture(
        context: ExpressionContext<'a>,
        params: &'a [SQLParam],
        cancellation: uqa_core::CancellationToken,
        control: &ProductionControl<'_>,
    ) -> Result<SharedExpressionEvaluator<'a>, SQLError> {
        let memory = control.reserve(size_of::<Self>())?;
        Ok(Arc::new(Self {
            context,
            params,
            cancellation,
            _memory: memory,
        }))
    }

    fn evaluate_physical_scoped(
        &self,
        expression: &ScalarExpr,
        schema: &crate::RowSchema,
        row: &crate::PhysicalRow,
        states: Option<&crate::scalar::FunctionCallStates>,
    ) -> ExecResult<Value> {
        self.cancellation.check().map_err(SQLError::from)?;
        let view = schema.view(row);
        let hook = self.context.as_ref();
        let mut context = PhysicalEvalContext::from_row_lookup(&view, self.params)
            .with_row_schema(schema)
            .with_function_hook(hook)
            .with_subquery_runner(hook)
            .with_physical_outer_row(schema, row);
        if let Some(states) = states {
            context = context.with_function_states(states);
        }
        if let ScalarExpr::Func {
            binding: Some(binding),
            ..
        } = expression
        {
            hook.require_builtin_execute(binding)?;
        }
        if let Some((name, args)) = intercepted_call(expression, self) {
            let mut evaluate = |expr: &ScalarExpr| {
                eval_physical_scalar(expr, self.context.subquery_plans(), &context)
            };
            if let Some(value) =
                self.context
                    .intercept_function(name, args, &view, &mut evaluate)?
            {
                return Ok(value);
            }
        }
        Ok(eval_physical_scalar(
            expression,
            self.context.subquery_plans(),
            &context,
        )?)
    }
}

impl ExpressionEvaluator for ScopedExpressionEvaluator<'_> {
    fn enum_labels(&self) -> Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog> {
        uqa_sql::expr::EngineHook::enum_labels(self.context.as_ref())
    }

    fn evaluate(&self, expression: &ScalarExpr, row: &dyn RowLookup) -> ExecResult<Value> {
        self.cancellation.check().map_err(SQLError::from)?;
        let hook = self.context.as_ref();
        let context = PhysicalEvalContext::from_row_lookup(row, self.params)
            .with_function_hook(hook)
            .with_subquery_runner(hook);
        if let ScalarExpr::Func {
            binding: Some(binding),
            ..
        } = expression
        {
            hook.require_builtin_execute(binding)?;
        }
        if let Some((name, args)) = intercepted_call(expression, self) {
            let mut evaluate = |expr: &ScalarExpr| {
                eval_physical_scalar(expr, self.context.subquery_plans(), &context)
            };
            if let Some(value) = self
                .context
                .intercept_function(name, args, row, &mut evaluate)?
            {
                return Ok(value);
            }
        }
        Ok(eval_physical_scalar(
            expression,
            self.context.subquery_plans(),
            &context,
        )?)
    }

    fn evaluate_physical(
        &self,
        expression: &ScalarExpr,
        schema: &crate::RowSchema,
        row: &crate::PhysicalRow,
    ) -> ExecResult<Value> {
        self.evaluate_physical_scoped(expression, schema, row, None)
    }

    fn evaluate_physical_with_function_states(
        &self,
        expression: &ScalarExpr,
        schema: &crate::RowSchema,
        row: &crate::PhysicalRow,
        states: &crate::scalar::FunctionCallStates,
    ) -> ExecResult<Value> {
        self.evaluate_physical_scoped(expression, schema, row, Some(states))
    }

    fn parameters(&self) -> &[SQLParam] {
        self.params
    }

    fn expression_type(
        &self,
        expression: &ScalarExpr,
        schema: &crate::RowSchema,
    ) -> Result<Option<uqa_sql::ast::ColumnType>, SQLError> {
        crate::scalar_type_with_resolver(expression, schema, self.params, self)
    }

    fn bind_type_introspection(
        &self,
        expression: ScalarExpr,
        schema: &crate::RowSchema,
    ) -> ScalarExpr {
        crate::bind_type_introspection_with_resolver(expression, schema, self.params, self)
    }
    fn bind_type_introspection_owned(
        &self,
        expression: uqa_sql::plan::OwnedScalarExpr,
        schema: &crate::RowSchema,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_sql::plan::OwnedScalarExpr, SQLError> {
        uqa_sql::bind_type_introspection_owned(expression, schema, self.params, Some(self), control)
    }

    fn expression_type_with_control(
        &self,
        expression: &ScalarExpr,
        schema: &crate::RowSchema,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<uqa_sql::ColumnType>>, SQLError> {
        uqa_sql::scalar_type_with_resolver_and_control(
            expression,
            schema,
            self.params,
            Some(self),
            control,
        )
    }
}

fn intercepted_call<'expression>(
    expression: &'expression ScalarExpr,
    resolver: &dyn FunctionTypeResolver,
) -> Option<(&'expression str, &'expression [ScalarExpr])> {
    let ScalarExpr::Func {
        name,
        binding,
        args,
        ..
    } = expression
    else {
        return None;
    };
    match binding {
        Some(binding)
            if binding.builtin
                && binding.dispatch.is_none()
                && uqa_sql::catalog::builtin_routines::AGEFunction::bound(binding.builtin_oid)
                    .is_none()
                && binding.resolution_error.is_none() =>
        {
            Some((&binding.name, args))
        }
        None if !resolver.has_untyped_function(name) => Some((name, args)),
        _ => None,
    }
}

impl FunctionTypeResolver for ScopedExpressionEvaluator<'_> {
    fn require_namespace_usage_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        self.context
            .require_namespace_usage_with_control(name, control)
    }

    fn has_untyped_function_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        self.context
            .has_untyped_function_with_control(name, control)
    }

    fn multirange_member_type_with_control(
        &self,
        ty: &uqa_sql::ColumnType,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<uqa_sql::ColumnType>>, SQLError> {
        self.context
            .multirange_member_type_with_control(ty, control)
    }

    fn resolve_collation_name_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<u32>, SQLError> {
        self.context
            .resolve_collation_name_with_control(name, control)
    }

    fn is_scalar_function_binding_with_control(
        &self,
        binding: &uqa_sql::ast::FunctionBinding,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        self.context
            .is_scalar_function_binding_with_control(binding, control)
    }

    fn format_type_name_with_control(
        &self,
        ty: &uqa_sql::ColumnType,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<String>, SQLError> {
        self.context.format_type_name_with_control(ty, control)
    }

    fn resolve_type_name_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<uqa_sql::ColumnType>>, SQLError> {
        FunctionTypeResolver::resolve_type_name_with_control(self.context.as_ref(), name, control)
    }

    fn resolve_scalar_subquery_type_with_control(
        &self,
        subquery: crate::SubqueryId,
        outer_schema: &crate::RowSchema,
        params: &[SQLParam],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<uqa_sql::ColumnType>>, SQLError> {
        self.context.resolve_scalar_subquery_type_with_control(
            subquery,
            outer_schema,
            params,
            control,
        )
    }

    fn resolve_function_type_with_control(
        &self,
        name: &str,
        binding: Option<&uqa_sql::ast::FunctionBinding>,
        argument_names: &[Option<String>],
        argument_types: &[Option<uqa_sql::ColumnType>],
        explicit_variadic: bool,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<uqa_sql::ColumnType>>, SQLError> {
        self.context.resolve_function_type_with_control(
            name,
            binding,
            argument_names,
            argument_types,
            explicit_variadic,
            control,
        )
    }

    fn resolve_function_overload_with_control(
        &self,
        name: &str,
        binding: Option<&uqa_sql::ast::FunctionBinding>,
        argument_names: &[Option<String>],
        argument_types: &[Option<uqa_sql::ColumnType>],
        explicit_variadic: bool,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<crate::ResolvedFunctionOverload>>, SQLError> {
        self.context.resolve_function_overload_with_control(
            name,
            binding,
            argument_names,
            argument_types,
            explicit_variadic,
            control,
        )
    }

    fn resolve_function_overload_with_builtins_and_control(
        &self,
        name: &str,
        binding: Option<&uqa_sql::ast::FunctionBinding>,
        argument_names: &[Option<String>],
        argument_types: &[Option<uqa_sql::ColumnType>],
        explicit_variadic: bool,
        builtins: &[uqa_sql::BuiltinFunctionOverload],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<crate::ResolvedFunctionOverload>>, SQLError> {
        self.context
            .resolve_function_overload_with_builtins_and_control(
                name,
                binding,
                argument_names,
                argument_types,
                explicit_variadic,
                builtins,
                control,
            )
    }

    fn format_type_name(&self, ty: &uqa_sql::ColumnType) -> Result<String, SQLError> {
        self.context.format_type_name(ty)
    }

    fn has_untyped_function(&self, name: &str) -> bool {
        self.context.has_untyped_function(name)
    }

    fn resolve_type_name(&self, name: &str) -> Result<Option<uqa_sql::ast::ColumnType>, SQLError> {
        FunctionTypeResolver::resolve_type_name(self.context.as_ref(), name)
    }

    fn resolve_collation_name(&self, name: &str) -> Result<Option<u32>, SQLError> {
        self.context.resolve_collation_name(name)
    }

    fn enum_labels(&self) -> Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog> {
        FunctionTypeResolver::enum_labels(self.context.as_ref())
    }

    fn composite_types(&self) -> Option<&dyn uqa_sql::expr::composites::CompositeTypeCatalog> {
        FunctionTypeResolver::composite_types(self.context.as_ref())
    }

    fn resolve_function_type(
        &self,
        name: &str,
        binding: Option<&uqa_sql::ast::FunctionBinding>,
        argument_names: &[Option<String>],
        argument_types: &[Option<uqa_sql::ast::ColumnType>],
        explicit_variadic: bool,
    ) -> Result<Option<uqa_sql::ast::ColumnType>, SQLError> {
        self.context.resolve_function_type(
            name,
            binding,
            argument_names,
            argument_types,
            explicit_variadic,
        )
    }

    fn resolve_function_overload(
        &self,
        name: &str,
        binding: Option<&uqa_sql::ast::FunctionBinding>,
        argument_names: &[Option<String>],
        argument_types: &[Option<uqa_sql::ast::ColumnType>],
        explicit_variadic: bool,
    ) -> Result<Option<crate::ResolvedFunctionOverload>, SQLError> {
        self.context.resolve_function_overload(
            name,
            binding,
            argument_names,
            argument_types,
            explicit_variadic,
        )
    }

    fn is_scalar_function_binding(
        &self,
        binding: &uqa_sql::ast::FunctionBinding,
    ) -> Result<bool, SQLError> {
        self.context.is_scalar_function_binding(binding)
    }

    fn resolve_function_overload_with_builtins(
        &self,
        name: &str,
        binding: Option<&uqa_sql::ast::FunctionBinding>,
        argument_names: &[Option<String>],
        argument_types: &[Option<uqa_sql::ast::ColumnType>],
        explicit_variadic: bool,
        builtins: &[crate::BuiltinFunctionOverload],
    ) -> Result<Option<crate::ResolvedFunctionOverload>, SQLError> {
        self.context.resolve_function_overload_with_builtins(
            name,
            binding,
            argument_names,
            argument_types,
            explicit_variadic,
            builtins,
        )
    }

    fn resolve_scalar_subquery_type(
        &self,
        subquery: crate::SubqueryId,
        outer_schema: &crate::RowSchema,
        params: &[SQLParam],
    ) -> Result<Option<uqa_sql::ast::ColumnType>, SQLError> {
        self.context
            .resolve_scalar_subquery_type(subquery, outer_schema, params)
    }
}
