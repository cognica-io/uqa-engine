//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Serializable scalar SQL IR shared by analysis, planning, and execution.

mod call_arguments;
pub(crate) use call_arguments::{
    scalar_call_argument_value_owned, scalar_call_arguments_with_work,
};
pub(crate) mod children;
mod collation;
mod equality;
mod quantified;
pub use quantified::{ArrayComparison, BoundSubqueryTest};
pub(crate) mod observation;
pub(crate) mod ownership;
pub use collation::ResultCollation;
pub(crate) mod retained;
mod traversal;
pub use call_arguments::{
    analyze_expression_call_arguments, analyze_expression_call_arguments_with_control,
    scalar_call_argument, scalar_call_arguments, scalar_call_arguments_with_control,
    validate_scalar_call_arguments, ScalarCallArgument,
};
pub use retained::{
    literal_value_with_control, ConstantValueSource, ConstantValueStorage, LiteralValue,
    RetainedConstantValue, RetainedLiteralData, RetainedScalarLiteral, ScalarOperand,
};

use crate::ast::{
    BinaryOp, ColumnType, FrameExclusion, FrameMode, FunctionBinding, FunctionOrderSyntax,
    InternalColumnRef, NullsOrder, WindowCallModifiers,
};
use uqa_core::Value;

/// Index into the query children owned by the enclosing expression plan.
pub type SubqueryId = usize;

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub enum ScalarExpr {
    Star,
    QualifiedStar(crate::ast::ReferenceName),
    Default,
    Column(crate::ast::ReferenceName),
    /// Logical position in an already-bound physical row schema. This variant is introduced only after relational binding so duplicate SQL labels remain independently addressable.
    Position(usize),
    /// Structural executor-only attribute, resolved independently of SQL relation and column names.
    InternalColumn(InternalColumnRef),
    QualifiedColumn {
        qualifier: String,
        column: crate::ast::ReferenceName,
    },
    Literal(Value),
    /// An already-coerced runtime datum whose declared type must survive lowering.
    TypedLiteral {
        value: Value,
        ty: String,
        /// Selected implicit result collation; absent metadata retains the declared type default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        collation_oid: Option<u32>,
        /// Original composite input retained across non-invertible descriptor changes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        composite_source: Option<Box<crate::expr::composites::CompositeConstantSource>>,
        /// Resolved identity of an already-bound datum, including domain OIDs and type modifiers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bound_type: Option<ColumnType>,
        /// Original SQL parameter slot when specialization replaces a bare parameter.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parameter_index: Option<usize>,
    },
    /// An analyzed expression's fixed result metadata, retained while optimizations replace or discard its inputs. This is an identity on values, not a new SQL COLLATE clause or cast.
    Collated {
        expr: Box<Self>,
        ty: ColumnType,
        collation: ResultCollation,
    },
    Param(usize),
    Func {
        name: crate::ast::CallName,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binding: Option<FunctionBinding>,
        args: Vec<Self>,
        distinct: bool,
        order_by: Vec<ScalarOrder>,
        #[serde(default, skip_serializing_if = "FunctionOrderSyntax::is_legacy")]
        order_syntax: FunctionOrderSyntax,
        filter: Option<Box<Self>>,
    },
    Array(Vec<Self>),
    Row(Vec<Self>),
    CompositeRow {
        items: Vec<Self>,
        binding: crate::ast::CompositeRowBinding,
        /// Resolved result identity for physical inference without catalog callbacks.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bound_type: Option<ColumnType>,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<Self>,
        rhs: Box<Self>,
    },
    UnaryMinus(Box<Self>),
    Not(Box<Self>),
    And(Vec<Self>),
    Or(Vec<Self>),
    IsNull {
        expr: Box<Self>,
        negated: bool,
    },
    Between {
        expr: Box<Self>,
        low: Box<Self>,
        high: Box<Self>,
    },
    InList {
        expr: Box<Self>,
        list: Vec<Self>,
        negated: bool,
    },
    /// A window function call; `filter` is an aggregate's `FILTER (WHERE ...)` condition.
    WindowCall {
        name: crate::ast::CallName,
        args: Vec<Self>,
        spec: ScalarWindowSpec,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filter: Option<Box<Self>>,
        #[serde(default, skip_serializing_if = "WindowCallModifiers::is_empty")]
        modifiers: WindowCallModifiers,
    },
    Case {
        base: Option<Box<Self>>,
        when: Vec<(Self, Self)>,
        else_branch: Option<Box<Self>>,
    },
    Cast {
        /// Analysis introduced this coercion rather than retaining an explicit SQL cast. Stored definitions must distinguish array coercions from explicit constructor conversions.
        #[serde(default, skip_serializing_if = "is_false")]
        implicit: bool,
        expr: Box<Self>,
        ty: String,
    },
    ScalarSubquery(SubqueryId),
    ArraySubquery(SubqueryId),
    Exists {
        subquery: SubqueryId,
        negated: bool,
    },
    InSubquery {
        expr: Box<Self>,
        subquery: SubqueryId,
        negated: bool,
    },
    QuantifiedSubquery {
        expr: Box<Self>,
        subquery: SubqueryId,
        operator: Vec<String>,
        quantifier: crate::ast::Quantifier,
        #[serde(default)]
        test: Option<Box<BoundSubqueryTest>>,
    },
    /// An evaluated constant with shared bounded payload ownership. Serialized plans retain the ordinary literal representation; their reader can choose storage again at optimization.
    #[serde(skip_deserializing)]
    RetainedLiteral(RetainedScalarLiteral),
}

#[derive(serde::Serialize)]
#[serde(rename = "ScalarExpr")]
enum ScalarExprRef<'a> {
    Star,
    QualifiedStar(&'a crate::ast::ReferenceName),
    Default,
    Column(&'a crate::ast::ReferenceName),
    Position(usize),
    InternalColumn(&'a InternalColumnRef),
    QualifiedColumn {
        qualifier: &'a str,
        column: &'a crate::ast::ReferenceName,
    },
    Literal(&'a Value),
    TypedLiteral {
        value: &'a Value,
        ty: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        collation_oid: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        composite_source: Option<&'a crate::expr::composites::CompositeConstantSource>,
        #[serde(skip_serializing_if = "Option::is_none")]
        bound_type: Option<&'a ColumnType>,
        #[serde(skip_serializing_if = "Option::is_none")]
        parameter_index: Option<usize>,
    },
    Collated {
        expr: &'a ScalarExpr,
        ty: &'a ColumnType,
        collation: &'a ResultCollation,
    },
    Param(usize),
    Func {
        name: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        binding: Option<&'a FunctionBinding>,
        args: &'a [ScalarExpr],
        distinct: bool,
        order_by: &'a [ScalarOrder],
        #[serde(skip_serializing_if = "ref_is_legacy_syntax")]
        order_syntax: &'a FunctionOrderSyntax,
        filter: Option<&'a ScalarExpr>,
    },
    Array(&'a [ScalarExpr]),
    Row(&'a [ScalarExpr]),
    CompositeRow {
        items: &'a [ScalarExpr],
        binding: &'a crate::ast::CompositeRowBinding,
        #[serde(skip_serializing_if = "Option::is_none")]
        bound_type: Option<&'a ColumnType>,
    },
    Binary {
        op: &'a BinaryOp,
        lhs: &'a ScalarExpr,
        rhs: &'a ScalarExpr,
    },
    UnaryMinus(&'a ScalarExpr),
    Not(&'a ScalarExpr),
    And(&'a [ScalarExpr]),
    Or(&'a [ScalarExpr]),
    IsNull {
        expr: &'a ScalarExpr,
        negated: bool,
    },
    Between {
        expr: &'a ScalarExpr,
        low: &'a ScalarExpr,
        high: &'a ScalarExpr,
    },
    InList {
        expr: &'a ScalarExpr,
        list: &'a [ScalarExpr],
        negated: bool,
    },
    WindowCall {
        name: &'a str,
        args: &'a [ScalarExpr],
        spec: &'a ScalarWindowSpec,
        #[serde(skip_serializing_if = "Option::is_none")]
        filter: Option<&'a ScalarExpr>,
        #[serde(skip_serializing_if = "ref_is_empty_modifiers")]
        modifiers: &'a WindowCallModifiers,
    },
    Case {
        base: Option<&'a ScalarExpr>,
        when: &'a [(ScalarExpr, ScalarExpr)],
        else_branch: Option<&'a ScalarExpr>,
    },
    Cast {
        #[serde(skip_serializing_if = "is_false")]
        implicit: bool,
        expr: &'a ScalarExpr,
        ty: &'a str,
    },
    ScalarSubquery(SubqueryId),
    ArraySubquery(SubqueryId),
    Exists {
        subquery: SubqueryId,
        negated: bool,
    },
    InSubquery {
        expr: &'a ScalarExpr,
        subquery: SubqueryId,
        negated: bool,
    },
    QuantifiedSubquery {
        expr: &'a ScalarExpr,
        subquery: SubqueryId,
        operator: &'a [String],
        quantifier: crate::ast::Quantifier,
        #[serde(skip_serializing_if = "Option::is_none")]
        test: Option<&'a BoundSubqueryTest>,
    },
}

impl serde::Serialize for ScalarExpr {
    #[expect(
        clippy::too_many_lines,
        reason = "exhaustive match over ScalarExpr variants to avoid serde(untagged)"
    )]
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let borrowed = match self {
            Self::Star => ScalarExprRef::Star,
            Self::QualifiedStar(name) => ScalarExprRef::QualifiedStar(name),
            Self::Default => ScalarExprRef::Default,
            Self::Column(name) => ScalarExprRef::Column(name),
            Self::Position(pos) => ScalarExprRef::Position(*pos),
            Self::InternalColumn(col) => ScalarExprRef::InternalColumn(col),
            Self::QualifiedColumn { qualifier, column } => {
                ScalarExprRef::QualifiedColumn { qualifier, column }
            }
            Self::Literal(value) => ScalarExprRef::Literal(value),
            Self::TypedLiteral {
                value,
                ty,
                collation_oid,
                composite_source,
                bound_type,
                parameter_index,
            } => ScalarExprRef::TypedLiteral {
                value,
                ty,
                collation_oid: *collation_oid,
                composite_source: composite_source.as_deref(),
                bound_type: bound_type.as_ref(),
                parameter_index: *parameter_index,
            },
            Self::Collated {
                expr,
                ty,
                collation,
            } => ScalarExprRef::Collated {
                expr,
                ty,
                collation,
            },
            Self::Param(idx) => ScalarExprRef::Param(*idx),
            Self::Func {
                name,
                binding,
                args,
                distinct,
                order_by,
                order_syntax,
                filter,
            } => ScalarExprRef::Func {
                name,
                binding: binding.as_ref(),
                args,
                distinct: *distinct,
                order_by,
                order_syntax,
                filter: filter.as_deref(),
            },
            Self::Array(items) => ScalarExprRef::Array(items),
            Self::Row(items) => ScalarExprRef::Row(items),
            Self::CompositeRow {
                items,
                binding,
                bound_type,
            } => ScalarExprRef::CompositeRow {
                items,
                binding,
                bound_type: bound_type.as_ref(),
            },
            Self::Binary { op, lhs, rhs } => ScalarExprRef::Binary { op, lhs, rhs },
            Self::UnaryMinus(expr) => ScalarExprRef::UnaryMinus(expr),
            Self::Not(expr) => ScalarExprRef::Not(expr),
            Self::And(exprs) => ScalarExprRef::And(exprs),
            Self::Or(exprs) => ScalarExprRef::Or(exprs),
            Self::IsNull { expr, negated } => ScalarExprRef::IsNull {
                expr,
                negated: *negated,
            },
            Self::Between { expr, low, high } => ScalarExprRef::Between { expr, low, high },
            Self::InList {
                expr,
                list,
                negated,
            } => ScalarExprRef::InList {
                expr,
                list,
                negated: *negated,
            },
            Self::WindowCall {
                name,
                args,
                spec,
                filter,
                modifiers,
            } => ScalarExprRef::WindowCall {
                name,
                args,
                spec,
                filter: filter.as_deref(),
                modifiers,
            },
            Self::Case {
                base,
                when,
                else_branch,
            } => ScalarExprRef::Case {
                base: base.as_deref(),
                when,
                else_branch: else_branch.as_deref(),
            },
            Self::Cast { implicit, expr, ty } => ScalarExprRef::Cast {
                implicit: *implicit,
                expr,
                ty,
            },
            Self::ScalarSubquery(id) => ScalarExprRef::ScalarSubquery(*id),
            Self::ArraySubquery(id) => ScalarExprRef::ArraySubquery(*id),
            Self::Exists { subquery, negated } => ScalarExprRef::Exists {
                subquery: *subquery,
                negated: *negated,
            },
            Self::InSubquery {
                expr,
                subquery,
                negated,
            } => ScalarExprRef::InSubquery {
                expr,
                subquery: *subquery,
                negated: *negated,
            },
            Self::QuantifiedSubquery {
                expr,
                subquery,
                operator,
                quantifier,
                test,
            } => ScalarExprRef::QuantifiedSubquery {
                expr,
                subquery: *subquery,
                operator,
                quantifier: *quantifier,
                test: test.as_deref(),
            },
            Self::RetainedLiteral(literal) => return literal.serialize(serializer),
        };
        borrowed.serialize(serializer)
    }
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires a borrowed field"
)]
const fn ref_is_legacy_syntax(value: &&FunctionOrderSyntax) -> bool {
    value.is_legacy()
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires a borrowed field"
)]
const fn ref_is_empty_modifiers(value: &&WindowCallModifiers) -> bool {
    value.is_empty()
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ScalarOrder {
    pub expr: ScalarExpr,
    pub descending: bool,
    pub nulls: Option<NullsOrder>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ScalarWindowSpec {
    /// Canonical definition in the enclosing query block; absent in legacy inline plans.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<usize>,
    pub partition_by: Vec<ScalarExpr>,
    pub order_by: Vec<ScalarOrder>,
    pub frame: Option<ScalarWindowFrame>,
}

impl ScalarWindowSpec {
    /// Borrow each key and frame-offset root owned by this specification.
    pub fn expressions(&self) -> impl Iterator<Item = &ScalarExpr> {
        self.partition_by
            .iter()
            .chain(self.order_by.iter().map(|order| &order.expr))
            .chain(
                self.frame
                    .iter()
                    .flat_map(|frame| [&frame.start, &frame.end])
                    .filter_map(|bound| match bound {
                        ScalarFrameBound::Preceding(value) | ScalarFrameBound::Following(value) => {
                            Some(value.as_ref())
                        }
                        _ => None,
                    }),
            )
    }

    /// Mutably borrow each key and frame-offset root without visiting derived call copies.
    pub fn expressions_mut(&mut self) -> impl Iterator<Item = &mut ScalarExpr> {
        self.partition_by
            .iter_mut()
            .chain(self.order_by.iter_mut().map(|order| &mut order.expr))
            .chain(
                self.frame
                    .iter_mut()
                    .flat_map(|frame| [&mut frame.start, &mut frame.end])
                    .filter_map(|bound| match bound {
                        ScalarFrameBound::Preceding(value) | ScalarFrameBound::Following(value) => {
                            Some(value.as_mut())
                        }
                        _ => None,
                    }),
            )
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ScalarWindowFrame {
    pub mode: FrameMode,
    pub start: ScalarFrameBound,
    pub end: ScalarFrameBound,
    /// Whether the frame was written `BETWEEN start AND end`; see [`crate::ast::WindowFrame::between`].
    #[serde(default = "frame_written_between")]
    pub between: bool,
    #[serde(default, skip_serializing_if = "FrameExclusion::is_no_others")]
    pub exclusion: FrameExclusion,
}

/// Frames recorded before the spelling was kept were deparsed with `BETWEEN`.
const fn frame_written_between() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ScalarFrameBound {
    UnboundedPreceding,
    UnboundedFollowing,
    CurrentRow,
    Preceding(Box<ScalarExpr>),
    Following(Box<ScalarExpr>),
}

impl ScalarExpr {
    /// Literal inputs keep their identity when the value moves to retained storage.
    #[must_use]
    pub const fn is_literal(&self) -> bool {
        matches!(
            self,
            Self::Literal(_) | Self::TypedLiteral { .. } | Self::RetainedLiteral(_)
        )
    }

    /// A row constructor compared directly with a subquery consumes its individual SELECT outputs.
    #[must_use]
    pub fn row_subquery_operands(&self, right: &Self) -> Option<(&[Self], SubqueryId)> {
        match (self, right) {
            (Self::Row(fields), Self::ScalarSubquery(index)) => Some((fields, *index)),
            _ => None,
        }
    }

    pub(crate) fn written_type_name(&self) -> Option<&str> {
        match self {
            Self::Cast { ty, .. }
            | Self::TypedLiteral { ty, .. }
            | Self::CompositeRow {
                binding: crate::ast::CompositeRowBinding { ty, .. },
                ..
            } => Some(ty),
            _ => None,
        }
    }

    pub(crate) fn written_type_name_mut(&mut self) -> Option<&mut String> {
        match self {
            Self::Cast { ty, .. }
            | Self::TypedLiteral { ty, .. }
            | Self::CompositeRow {
                binding: crate::ast::CompositeRowBinding { ty, .. },
                ..
            } => Some(ty),
            _ => None,
        }
    }

    #[must_use]
    /// Relation qualifier of a named attribute or qualified wildcard.
    pub fn reference_qualifier(&self) -> Option<&str> {
        self.reference_range().map(|(_, name)| name)
    }

    pub(crate) fn reference_range(&self) -> Option<(&crate::ast::ReferenceName, &str)> {
        match self {
            Self::QualifiedColumn { qualifier, column } => Some((column, qualifier)),
            Self::QualifiedStar(qualifier) => Some((qualifier, qualifier)),
            _ => None,
        }
    }

    /// Rename qualification while retaining the original reference position.
    pub fn reference_qualifier_mut(&mut self) -> Option<&mut String> {
        match self {
            Self::QualifiedColumn { qualifier, .. } => Some(qualifier),
            Self::QualifiedStar(qualifier) => Some(qualifier),
            _ => None,
        }
    }

    /// Original one-based character position of a named SQL reference.
    pub fn reference_position(&self) -> Option<u32> {
        match self {
            Self::Column(name) | Self::QualifiedStar(name) => name.position(),
            Self::QualifiedColumn { column, .. } => column.position(),
            Self::Func { name, .. } | Self::WindowCall { name, .. } => name.position(),
            _ => None,
        }
    }

    /// Retain the caller's origin when binding replaces a name with its stored reference.
    pub fn set_reference_position(&mut self, position: Option<u32>) {
        match self {
            Self::Column(name)
            | Self::QualifiedStar(name)
            | Self::QualifiedColumn { column: name, .. } => name.set_position(position),
            Self::Func { name, .. } | Self::WindowCall { name, .. } => name.set_position(position),
            _ => {}
        }
    }

    pub fn qualified_column(
        qualifier: impl Into<String>,
        column: impl Into<crate::ast::ReferenceName>,
    ) -> Self {
        Self::QualifiedColumn {
            qualifier: qualifier.into(),
            column: column.into(),
        }
    }
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires a borrowed field"
)]
const fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
mod tests {
    use super::ScalarExpr;

    #[test]
    fn syntax_cast_origin_survives_owned_and_borrowed_lowering() {
        use crate::{ast::Expr, plan::ExpressionPlan};
        use uqa_core::{memory::MemoryBudget, CancellationToken};

        let legacy = r#"{"Cast":{"expr":{"Column":"value"},"ty":"bigint[]"}}"#;
        let explicit: Expr = serde_json::from_str(legacy).unwrap();
        assert!(matches!(
            explicit,
            Expr::Cast {
                implicit: false,
                ..
            }
        ));
        assert_eq!(serde_json::to_string(&explicit).unwrap(), legacy);
        let mut implicit = explicit;
        let Expr::Cast {
            implicit: origin, ..
        } = &mut implicit
        else {
            unreachable!()
        };
        *origin = true;
        let stored = serde_json::to_string(&implicit).unwrap();
        let restored: Expr = serde_json::from_str(&stored).unwrap();
        let expected = ExpressionPlan::lower(restored.clone()).scalar;
        assert!(matches!(expected, ScalarExpr::Cast { implicit: true, .. }));
        let budget = MemoryBudget::new(1 << 20);
        let token = CancellationToken::new();
        let borrowed =
            ExpressionPlan::lower_column_budgeted(&restored, &budget, &token, &token).unwrap();
        assert_eq!(*borrowed, expected);
    }

    #[test]
    fn cast_origin_survives_storage_and_legacy_casts_remain_explicit() {
        let legacy = r#"{"Cast":{"expr":{"Column":"value"},"ty":"bigint[]"}}"#;
        let explicit: ScalarExpr = serde_json::from_str(legacy).unwrap();
        assert!(matches!(
            explicit,
            ScalarExpr::Cast {
                implicit: false,
                ..
            }
        ));
        assert_eq!(serde_json::to_string(&explicit).unwrap(), legacy);
        let mut implicit = explicit.clone();
        let ScalarExpr::Cast {
            implicit: origin, ..
        } = &mut implicit
        else {
            unreachable!()
        };
        *origin = true;
        let stored = serde_json::to_string(&implicit).unwrap();
        assert_eq!(
            serde_json::from_str::<ScalarExpr>(&stored).unwrap(),
            implicit
        );
        assert_ne!(implicit, explicit);
    }
}
