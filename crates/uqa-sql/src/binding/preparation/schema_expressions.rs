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
pub(crate) enum SchemaExpressionKind {
    Generated,
    IndexKey,
    IndexPredicate,
    Statistics,
    Publication,
    TypeTransform,
    PartitionBound,
    PartitionKey,
    DomainCheck,
    TableCheck,
    RowPolicy,
    TriggerWhen,
    RuleWhere,
    CopyWhere,
    Default,
    RoutineDefault,
}

impl SchemaExpressionKind {
    fn placement_error(self, state: &str, calls: &str, name: &crate::ast::CallName) -> SQLError {
        let diagnostic = error(
            state,
            format!("{calls} are not allowed in {}", self.plural()),
        );
        diagnostic.at_position(self.call_position(name))
    }

    fn call_position(self, name: &crate::ast::CallName) -> Option<u32> {
        match self {
            Self::RowPolicy | Self::PartitionKey | Self::DomainCheck => None,
            _ => name.position(),
        }
    }

    fn singular(self) -> &'static str {
        match self {
            Self::TypeTransform => "transform expression",
            Self::DomainCheck | Self::TableCheck => "check constraint",
            Self::RowPolicy => "policy expression",
            Self::TriggerWhen => "trigger WHEN condition",
            Self::CopyWhere => "COPY FROM WHERE condition",
            Self::RuleWhere | Self::Publication => "WHERE",
            Self::IndexKey => "index expression",
            Self::IndexPredicate => "index predicate",
            Self::Statistics => "statistics expression",
            Self::Generated => "column generation expression",
            Self::Default | Self::RoutineDefault => "DEFAULT expression",
            Self::PartitionBound => "partition bound",
            Self::PartitionKey => "partition key expression",
        }
    }

    fn plural(self) -> &'static str {
        match self {
            Self::TypeTransform => "transform expressions",
            Self::DomainCheck | Self::TableCheck => "check constraints",
            Self::RowPolicy => "policy expressions",
            Self::TriggerWhen => "trigger WHEN conditions",
            Self::CopyWhere => "COPY FROM WHERE conditions",
            Self::RuleWhere | Self::Publication => "WHERE",
            Self::IndexKey => "index expressions",
            Self::IndexPredicate => "index predicates",
            Self::Statistics => "statistics expressions",
            Self::Generated => "column generation expressions",
            Self::Default | Self::RoutineDefault => "DEFAULT expressions",
            Self::PartitionBound => "partition bound",
            Self::PartitionKey => "partition key expressions",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct SchemaExpressionContext<'a> {
    pub(super) aggregates: &'a dyn AggregateClassifier,
    pub(super) kind: SchemaExpressionKind,
}

pub(super) struct SchemaAnalysis<'a> {
    context: Option<SchemaExpressionContext<'a>>,
    nested: bool,
    levels: Option<Box<AggregateLevels>>,
}

impl<'a> SchemaAnalysis<'a> {
    pub(super) fn new(
        context: Option<SchemaExpressionContext<'a>>,
        control: &ProductionControl<'_>,
    ) -> Self {
        Self {
            context,
            nested: false,
            levels: context
                .is_none_or(|context| {
                    matches!(
                        context.kind,
                        SchemaExpressionKind::RowPolicy | SchemaExpressionKind::RuleWhere
                    )
                })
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
            .and_then(|analysis| analysis.context)
    }
}

impl Default for SchemaAnalysis<'_> {
    fn default() -> Self {
        Self::new(None, &ProductionControl::uncontrolled())
    }
}
impl SchemaContext for SchemaAnalysis<'_> {
    fn analysis(&self) -> Option<&SchemaAnalysis<'_>> {
        Some(self)
    }
    fn set_nested(&mut self, nested: bool) -> bool {
        std::mem::replace(&mut self.nested, nested)
    }
    fn aggregate_levels(&mut self) -> Option<&mut AggregateLevels> {
        self.levels.as_deref_mut()
    }
}

impl SchemaContext for () {}

// Ordinary query analysis only owns query levels. In particular, the resumable
// binder never retains a borrowed schema classifier across a suspension.
impl SchemaContext for Box<AggregateLevels> {
    fn aggregate_levels(&mut self) -> Option<&mut AggregateLevels> {
        Some(self)
    }
}

impl Default for AggregateLevels {
    fn default() -> Self {
        Self::new(&ProductionControl::uncontrolled())
    }
}

impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    pub(super) fn call_diagnostic(&self, name: &crate::ast::CallName, error: SQLError) -> SQLError {
        let position = self.schema_expression.schema_expression().map_or_else(
            || name.position(),
            |context| context.kind.call_position(name),
        );
        error.at_position(position)
    }

    pub(super) fn check_schema_column(
        &self,
        expression: &ScalarExpr,
        input: &RowSchema,
    ) -> Result<(), SQLError> {
        use SchemaExpressionKind as Kind;
        let Some(context) = self.schema_expression.schema_expression() else {
            return Ok(());
        };
        if matches!(context.kind, Kind::PartitionBound) {
            if let ScalarExpr::Param(index) = expression {
                return Err(error("42P02", format!("there is no parameter ${index}")));
            }
        }
        // transformColumnRef checks the enclosing expression kind before
        // resolving any relation or database component of the reference.
        if matches!(context.kind, Kind::Default | Kind::PartitionBound)
            && matches!(
                expression,
                ScalarExpr::Column(_)
                    | ScalarExpr::QualifiedColumn { .. }
                    | ScalarExpr::QualifiedStar(_)
                    | ScalarExpr::Position(_)
                    | ScalarExpr::InternalColumn(_)
            )
        {
            let place = if matches!(context.kind, Kind::PartitionBound) {
                "partition bound expression"
            } else {
                context.kind.singular()
            };
            return Err(error(
                "0A000",
                format!("cannot use column reference in {place}"),
            ));
        }
        if let Some((name, qualifier)) = expression.reference_range() {
            let namespace = name.namespace()?;
            if !input.has_range(namespace, qualifier) {
                return Err(input.unknown_range(namespace, qualifier, None));
            }
        }
        if !matches!(context.kind, Kind::TableCheck) {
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

    pub(super) fn place_window(
        &mut self,
        name: &crate::ast::CallName,
        call: (&[ScalarExpr], bool, crate::ast::WindowCallModifiers),
        input: &RowSchema,
    ) -> Result<(), SQLError> {
        let placement = if let Some(context) = self.schema_expression.schema_expression() {
            context
                .kind
                .placement_error("42P20", "window functions", name)
        } else if let Some(levels) = self.schema_expression.aggregate_levels() {
            levels.finish_window(name.position(), &self.scope.control())?;
            let Err(placement) = self.scope.set_placement.admit_window() else {
                return Ok(());
            };
            placement.at_position(name.position())
        } else {
            return Ok(());
        };
        // An invalid signature fails before its placement is considered.
        super::super::analysis::validate_window_function(
            self.routines,
            name,
            call,
            input,
            &[],
            self.routines,
        )?;
        Err(placement)
    }

    pub(super) fn place_function(
        &mut self,
        expression: &ScalarExpr,
        selected: Option<&FunctionBinding>,
        input: &RowSchema,
    ) -> Result<(), SQLError> {
        let tracking_levels = self.schema_expression.aggregate_levels().is_some();
        let analysis = self.schema_expression.analysis();
        let context = analysis.and_then(|analysis| analysis.context);
        let nested = analysis.is_some_and(|analysis| analysis.nested);
        if !tracking_levels && (nested || context.is_none()) {
            return Ok(());
        }
        let kind = context.map(|ctx| ctx.kind);
        let ScalarExpr::Func { name, args, .. } = expression else {
            unreachable!("schema expression call context");
        };
        let scalar = selected
            .map(|binding| self.routines.is_scalar_function_binding(binding))
            .transpose()?
            .unwrap_or(false);
        if !scalar
            && (crate::semantics::is_builtin_aggregate_call(name, selected)
                || context.map_or_else(
                    || self.routines.has_registered_aggregate_function(name),
                    |ctx| ctx.aggregates.is_registered_aggregate(name),
                ))
        {
            if let Some(levels) = self.schema_expression.aggregate_levels() {
                if levels.finish_aggregate(
                    name.position(),
                    self.scope.set_placement,
                    &self.scope.control(),
                )? != 0
                {
                    return Ok(());
                }
            }
            return if let Some(kind) = kind {
                Err(kind.placement_error("42803", "aggregate functions", name))
            } else {
                self.scope
                    .set_placement
                    .admit_aggregate()
                    .map_err(|error| error.at_position(name.position()))
            };
        }
        let Some(kind) = kind.filter(|_| !nested) else {
            return Ok(());
        };
        if crate::semantics::sets::validation::function_may_return_set(
            self.routines,
            self.routines,
            name,
            selected,
            args,
            input,
            &[],
        )? {
            return Err(kind.placement_error("0A000", "set-returning functions", name));
        }
        Ok(())
    }
}
