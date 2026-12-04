//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Expression-kind restrictions at the ordered SQL binding boundary.

use crate::binding::preparation::LiteralInput;

use super::{error, Preparation, RowSchema, SQLError, ScalarExpr};
use crate::ast::FunctionBinding;
use crate::plan::AggregateClassifier;

#[derive(Clone, Copy)]
pub(super) enum SchemaExpressionKind {
    TypeTransform,
    DomainCheck,
    TableCheck,
    RowPolicy,
    Default,
}

impl SchemaExpressionKind {
    fn singular(self) -> &'static str {
        match self {
            Self::TypeTransform => "transform expression",
            Self::DomainCheck | Self::TableCheck => "check constraint",
            Self::RowPolicy => "policy expression",
            Self::Default => "DEFAULT expression",
        }
    }

    fn plural(self) -> &'static str {
        match self {
            Self::TypeTransform => "transform expressions",
            Self::DomainCheck | Self::TableCheck => "check constraints",
            Self::RowPolicy => "policy expressions",
            Self::Default => "DEFAULT expressions",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct SchemaExpressionContext<'a> {
    pub(super) aggregates: &'a dyn AggregateClassifier,
    pub(super) kind: SchemaExpressionKind,
}

pub(super) trait SchemaContext: Default {
    fn schema_expression(&self) -> Option<SchemaExpressionContext<'_>>;
}

impl SchemaContext for Option<SchemaExpressionContext<'_>> {
    fn schema_expression(&self) -> Option<SchemaExpressionContext<'_>> {
        *self
    }
}

impl SchemaContext for () {
    fn schema_expression(&self) -> Option<SchemaExpressionContext<'_>> {
        None
    }
}

impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    pub(super) fn check_schema_column(&self, expression: &ScalarExpr) -> Result<(), SQLError> {
        if !self
            .schema_expression
            .schema_expression()
            .is_some_and(|context| matches!(context.kind, SchemaExpressionKind::TableCheck))
        {
            return Ok(());
        }
        let (ScalarExpr::Column(column) | ScalarExpr::QualifiedColumn { column, .. }) = expression
        else {
            return Ok(());
        };
        if column != "tableoid"
            && crate::schema::columns::POSTGRES_SYSTEM_COLUMNS.contains(&column.as_str())
        {
            return Err(error(
                "42P10",
                format!("system column \"{column}\" reference in check constraint is invalid"),
            ));
        }
        Ok(())
    }

    pub(super) fn check_schema_subquery(&self, expression: &ScalarExpr) -> Result<(), SQLError> {
        let Some(context) = self.schema_expression.schema_expression() else {
            return Ok(());
        };
        if !matches!(context.kind, SchemaExpressionKind::RowPolicy)
            && matches!(
                expression,
                ScalarExpr::ScalarSubquery(_)
                    | ScalarExpr::Exists { .. }
                    | ScalarExpr::InSubquery { .. }
            )
        {
            return Err(error(
                "0A000",
                format!("cannot use subquery in {}", context.kind.singular()),
            ));
        }
        Ok(())
    }

    pub(super) fn check_schema_window(
        &self,
        name: &str,
        call: (&[ScalarExpr], bool, crate::ast::WindowCallModifiers),
        input: &RowSchema,
    ) -> Result<(), SQLError> {
        let Some(context) = self.schema_expression.schema_expression() else {
            return Ok(());
        };
        super::super::analysis::validate_window_function(
            self.routines,
            name,
            call,
            input,
            &[],
            self.routines,
        )?;
        Err(error(
            "42P20",
            format!(
                "window functions are not allowed in {}",
                context.kind.plural()
            ),
        ))
    }

    pub(super) fn check_schema_function(
        &self,
        expression: &ScalarExpr,
        selected: Option<&FunctionBinding>,
        input: &RowSchema,
    ) -> Result<(), SQLError> {
        let Some(context) = self.schema_expression.schema_expression() else {
            return Ok(());
        };
        let ScalarExpr::Func { name, args, .. } = expression else {
            unreachable!("schema expression call context");
        };
        let scalar = selected
            .map(|binding| self.routines.is_scalar_function_binding(binding))
            .transpose()?
            .unwrap_or(false);
        if !scalar
            && (crate::semantics::is_builtin_aggregate_call(name, selected)
                || context.aggregates.is_registered_aggregate(name))
        {
            return Err(error(
                "42803",
                format!(
                    "aggregate functions are not allowed in {}",
                    context.kind.plural()
                ),
            ));
        }
        if crate::semantics::sets::validation::function_may_return_set(
            self.routines,
            self.routines,
            name,
            selected,
            args,
            input,
            &[],
        )? {
            return Err(error(
                "0A000",
                format!(
                    "set-returning functions are not allowed in {}",
                    context.kind.plural()
                ),
            ));
        }
        Ok(())
    }
}
