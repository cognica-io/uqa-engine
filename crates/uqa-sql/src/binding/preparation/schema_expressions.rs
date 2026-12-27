//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Expression-kind restrictions at the ordered SQL binding boundary.

use crate::binding::preparation::LiteralInput;

use super::{
    aggregate_levels::AggregateLevels, error, Preparation, RowSchema, SQLError, ScalarExpr,
};
use crate::ast::FunctionBinding;
use crate::plan::AggregateClassifier;
use uqa_core::memory::ProductionControl;

#[derive(Clone, Copy)]
pub(super) enum SchemaExpressionKind {
    TypeTransform,
    DomainCheck,
    TableCheck,
    RowPolicy,
    TriggerWhen,
    RuleWhere,
    Default,
}

impl SchemaExpressionKind {
    fn singular(self) -> &'static str {
        match self {
            Self::TypeTransform => "transform expression",
            Self::DomainCheck | Self::TableCheck => "check constraint",
            Self::RowPolicy => "policy expression",
            Self::TriggerWhen => "trigger WHEN condition",
            Self::RuleWhere => "WHERE",
            Self::Default => "DEFAULT expression",
        }
    }

    fn plural(self) -> &'static str {
        match self {
            Self::TypeTransform => "transform expressions",
            Self::DomainCheck | Self::TableCheck => "check constraints",
            Self::RowPolicy => "policy expressions",
            Self::TriggerWhen => "trigger WHEN conditions",
            Self::RuleWhere => "WHERE",
            Self::Default => "DEFAULT expressions",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct SchemaExpressionContext<'a> {
    pub(super) aggregates: &'a dyn AggregateClassifier,
    pub(super) kind: SchemaExpressionKind,
}

pub(super) struct SchemaAnalysis<'a> {
    context: SchemaExpressionContext<'a>,
    nested: bool,
    levels: Option<Box<AggregateLevels>>,
}

impl<'a> SchemaAnalysis<'a> {
    pub(super) fn new(
        context: SchemaExpressionContext<'a>,
        control: &ProductionControl<'_>,
    ) -> Self {
        Self {
            context,
            nested: false,
            levels: matches!(
                context.kind,
                SchemaExpressionKind::RowPolicy | SchemaExpressionKind::RuleWhere
            )
            .then(|| Box::new(AggregateLevels::new(control))),
        }
    }
}

pub(super) trait SchemaContext: Default {
    fn analysis(&self) -> Option<&SchemaAnalysis<'_>> {
        None
    }
    fn set_nested(&mut self, _nested: bool) -> bool {
        false
    }
    fn aggregate_levels(&mut self) -> Option<&mut AggregateLevels> {
        None
    }

    fn schema_expression(&self) -> Option<SchemaExpressionContext<'_>> {
        self.analysis()
            .filter(|analysis| !analysis.nested)
            .map(|analysis| analysis.context)
    }
}

impl SchemaContext for Option<SchemaAnalysis<'_>> {
    fn analysis(&self) -> Option<&SchemaAnalysis<'_>> {
        self.as_ref()
    }
    fn set_nested(&mut self, nested: bool) -> bool {
        self.as_mut()
            .is_some_and(|analysis| std::mem::replace(&mut analysis.nested, nested))
    }
    fn aggregate_levels(&mut self) -> Option<&mut AggregateLevels> {
        self.as_mut()?.levels.as_deref_mut()
    }
}

impl SchemaContext for () {}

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
        use crate::schema::columns::SystemAttribute;
        if SystemAttribute::from_name(column).is_some()
            && SystemAttribute::check_attribute(column).is_none()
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
        if !matches!(
            context.kind,
            SchemaExpressionKind::RowPolicy | SchemaExpressionKind::RuleWhere
        ) && matches!(
            expression,
            ScalarExpr::ScalarSubquery(_)
                | ScalarExpr::ArraySubquery(_)
                | ScalarExpr::Exists { .. }
                | ScalarExpr::InSubquery { .. }
                | ScalarExpr::QuantifiedSubquery { .. }
        ) {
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
        &mut self,
        expression: &ScalarExpr,
        selected: Option<&FunctionBinding>,
        input: &RowSchema,
    ) -> Result<(), SQLError> {
        let Some(analysis) = self.schema_expression.analysis() else {
            return Ok(());
        };
        if analysis.nested && analysis.levels.is_none() {
            return Ok(());
        }
        let kind = analysis.context.kind;
        let nested = analysis.nested;
        let ScalarExpr::Func { name, args, .. } = expression else {
            unreachable!("schema expression call context");
        };
        let scalar = selected
            .map(|binding| self.routines.is_scalar_function_binding(binding))
            .transpose()?
            .unwrap_or(false);
        if !scalar
            && (crate::semantics::is_builtin_aggregate_call(name, selected)
                || analysis.context.aggregates.is_registered_aggregate(name))
        {
            if let Some(levels) = self.schema_expression.aggregate_levels() {
                if levels.finish_aggregate(self.scope.set_placement, &self.scope.control())? != 0 {
                    return Ok(());
                }
            }
            return Err(error(
                "42803",
                format!("aggregate functions are not allowed in {}", kind.plural()),
            ));
        }
        if nested {
            return Ok(());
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
                    kind.plural()
                ),
            ));
        }
        Ok(())
    }
}
