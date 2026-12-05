//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Preserve row construction and the selected scalar operators in catalog comparisons.

use super::{values, BinaryOp, ColumnType, Encoder, Expr, Field, Node, SQLError, TypedNode};
use crate::catalog::type_metadata::pg_type_oid;
use crate::type_resolution::binary_operator_by_oid;
use crate::type_resolution::row_comparison;
use uqa_core::Value;

mod distinct;
mod inputs;
mod named;
mod stored;

pub(super) enum ComparisonField<'a> {
    Expression(&'a Expr),
    Converted(TypedNode),
}

impl Encoder<'_> {
    /// Use the same transformed operand as SQL analysis, including the definition-time layout of a named ROW.
    pub(super) fn subquery_comparison_fields<'a>(
        &self,
        left: &'a Expr,
    ) -> Result<Vec<ComparisonField<'a>>, SQLError> {
        let mut row = left;
        if matches!(left, Expr::Cast { .. }) {
            let plan = crate::plan::ExpressionPlan::lower(left.clone());
            let Some(depth) = crate::type_resolution::quantified_row_casts(
                &plan.scalar,
                self.context.schema,
                &[],
                self.context.types,
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )?
            else {
                return Ok(vec![ComparisonField::Expression(left)]);
            };
            for _ in 0..depth {
                let Expr::Cast { expr, .. } = row else {
                    return Err(super::super::invalid("invalid transformed row cast"));
                };
                row = expr;
            }
        }
        let fields = match row {
            Expr::Row(fields) => {
                return Ok(fields.iter().map(ComparisonField::Expression).collect())
            }
            Expr::CompositeRow { items, binding } => self.stored_row_fields(items, binding)?,
            Expr::Cast { expr, ty, .. } => {
                let target = self.resolve_type(ty)?;
                let ColumnType::Composite(reference) = &target else {
                    return Err(super::super::invalid(
                        "expected a named composite constructor",
                    ));
                };
                let fields = self
                    .anonymous_row_elements(expr)?
                    .ok_or_else(|| super::super::invalid("expected a row constructor"))?;
                self.named_row_fields(fields, &target, reference.oid)?
            }
            _ => return Ok(vec![ComparisonField::Expression(row)]),
        };
        Ok(fields.into_iter().map(ComparisonField::Converted).collect())
    }

    pub(super) fn row(&self, elements: &[Expr]) -> Result<TypedNode, SQLError> {
        inputs::anonymous_row(self.row_inputs(elements)?)
    }

    /// Observe a selected field from the same inputs used to construct the complete ROW.
    pub(super) fn row_with_selected_type(
        &self,
        elements: &[Expr],
        position: usize,
    ) -> Result<(TypedNode, Option<ColumnType>), SQLError> {
        let fields = self.row_inputs(elements)?;
        let selected = fields
            .get(position)
            .ok_or_else(|| super::super::invalid("invalid ROW field position"))?
            .ty()
            .cloned();
        Ok((inputs::anonymous_row(fields)?, selected))
    }

    pub(super) fn row_comparison(
        &self,
        op: BinaryOp,
        left: &[Expr],
        right: &[Expr],
    ) -> Result<TypedNode, SQLError> {
        row_comparison::validate_width(left.len(), right.len(), false)?;
        let operators = left
            .iter()
            .zip(right)
            .map(|(left, right)| self.scalar_binary(op, left, right));
        Self::row_comparison_operators(operators)
    }

    pub(super) fn row_comparison_operators(
        operators: impl Iterator<Item = Result<TypedNode, SQLError>>,
    ) -> Result<TypedNode, SQLError> {
        let mut operators = operators
            .map(|operator| {
                let operator = operator?;
                row_comparison::require_boolean(operator.type_ref()?)?;
                Ok(operator.node)
            })
            .collect::<Result<Vec<_>, SQLError>>()?;
        if operators.len() == 1 {
            return Ok(boolean_node(operators.pop().expect("one comparison")));
        }
        let operator_name = binary_operator_by_oid(operators[0].integer("opno")?)
            .ok_or_else(|| super::super::invalid("unknown row comparison operator"))?
            .name;
        let interpretations = operators
            .iter()
            .map(|node| {
                binary_operator_by_oid(node.integer("opno")?)
                    .ok_or_else(|| super::super::invalid("unknown row comparison operator"))
                    .map(|operator| {
                        operator
                            .row_comparison_interpretations()
                            .collect::<Vec<_>>()
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let comparison = row_comparison::interpretation(operator_name, &interpretations)?;
        match comparison.operator {
            crate::ast::ComparisonOperator::Equal => Ok(boolean_node(boolean("and", operators))),
            crate::ast::ComparisonOperator::NotEqual => Ok(boolean_node(boolean("or", operators))),
            _ => row_ordering_node(comparison.strategy, operators, interpretations),
        }
    }
}

fn row_ordering_node(
    comparison: i64,
    operators: Vec<Node>,
    interpretations: Vec<Vec<(i64, i64)>>,
) -> Result<TypedNode, SQLError> {
    let mut opnos = Vec::new();
    let mut families = Vec::new();
    let mut left = Vec::new();
    let mut right = Vec::new();
    for (mut operator, options) in operators.into_iter().zip(interpretations) {
        opnos.push(operator.integer("opno")?);
        families.push(
            options
                .into_iter()
                .find_map(|(candidate, family)| (candidate == comparison).then_some(family))
                .expect("common comparison interpretation"),
        );
        let arguments = operator
            .fields
            .iter_mut()
            .find_map(|(name, field)| (name == "args").then_some(field))
            .expect("scalar operator arguments");
        let Field::List(mut arguments) = std::mem::replace(arguments, Field::Null) else {
            return Err(super::super::invalid("invalid scalar operator arguments"));
        };
        if arguments.len() != 2 {
            return Err(super::super::invalid("invalid scalar operator arity"));
        }
        right.push(arguments.pop().expect("right argument"));
        left.push(arguments.pop().expect("left argument"));
    }
    Ok(boolean_node(Node::new(
        "ROWCOMPAREEXPR",
        [
            ("cmptype", comparison.into()),
            ("opnos", oid_list(opnos)),
            ("opfamilies", oid_list(families)),
            ("inputcollids", Field::Null),
            ("largs", Field::List(left)),
            ("rargs", Field::List(right)),
        ],
    )))
}

fn require_equal_width<T, U>(left: &[T], right: &[U]) -> Result<(), SQLError> {
    row_comparison::validate_width(left.len(), right.len(), true)
}

pub(super) fn node_list(values: Vec<Field>) -> Field {
    if values.is_empty() {
        Field::Null
    } else {
        Field::List(values)
    }
}

pub(super) fn oid_list(values: Vec<i64>) -> Field {
    number_list("o", values)
}

pub(super) fn number_list(tag: &str, values: Vec<i64>) -> Field {
    if values.is_empty() {
        return Field::Null;
    }
    Field::List(
        std::iter::once(Field::Atom(tag.into()))
            .chain(values.into_iter().map(Field::from))
            .collect(),
    )
}

fn boolean(operator: &str, values: Vec<Node>) -> Node {
    Node::new(
        "BOOLEXPR",
        [
            ("boolop", Field::Atom(operator.into())),
            (
                "args",
                Field::List(values.into_iter().map(Field::Node).collect()),
            ),
            ("location", (-1).into()),
        ],
    )
}

fn boolean_node(node: Node) -> TypedNode {
    TypedNode {
        node,
        ty: Some(ColumnType::Boolean),
    }
}
