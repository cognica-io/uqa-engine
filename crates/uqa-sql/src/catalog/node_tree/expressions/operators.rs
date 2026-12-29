//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scalar operator, array, and membership expression nodes.

use super::{
    operator_node, values, BinaryOp, ColumnType, Encoder, Expr, Field, Node, SQLError, TypedNode,
};
use crate::catalog::type_metadata::{pg_type_collation_oid, pg_type_oid};
use crate::type_resolution::{
    binary_operator_catalog_entry, binary_operator_types, common_type, unary_minus_catalog_entry,
};
use pg_query::protobuf::CoercionForm;

impl Encoder<'_> {
    pub(super) fn named_binary_operator(
        &self,
        name: &str,
        arguments: &[Expr],
    ) -> Result<TypedNode, SQLError> {
        let [left, right] = arguments else {
            return Err(SQLError::Internal(
                "invalid binary operator operands".into(),
            ));
        };
        self.bound_binary(
            crate::type_resolution::BinaryOperatorInput::from_token(name),
            left,
            right,
        )
    }

    pub(super) fn concatenation(&self, arguments: &[Expr]) -> Result<TypedNode, SQLError> {
        let [left, right] = arguments else {
            return Err(SQLError::Internal("invalid concatenation operands".into()));
        };
        let types = [self.expression_type(left)?, self.expression_type(right)?];
        let control = uqa_core::memory::ProductionControl::uncontrolled();
        let selected = crate::type_resolution::concatenation::select(
            types[0].as_ref(),
            types[1].as_ref(),
            &control,
        )?;
        let identity = selected.operator();
        let arguments = [
            self.encode(left, Some(selected.argument(0)))?,
            self.encode(right, Some(selected.argument(1)))?,
        ];
        let result = selected
            .into_result(&control)?
            .into_uncontrolled()
            .expect("ordinary catalog operator selection");
        Ok(operator_node(
            identity.oid,
            identity.function_oid,
            arguments,
            result,
        ))
    }

    pub(super) fn numeric_operator(
        &self,
        operator: crate::ast::NumericOperator,
        arguments: &[Expr],
    ) -> Result<TypedNode, SQLError> {
        let types = arguments
            .iter()
            .map(|arg| self.expression_type(arg))
            .collect::<Result<Vec<_>, _>>()?;
        let selected = crate::type_resolution::numeric_operator_types(operator, &types)?;
        let arguments = arguments
            .iter()
            .zip(&selected.arguments)
            .map(|(arg, ty)| self.encode(arg, Some(ty)))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(operator_node(
            selected.oid,
            selected.function_oid,
            arguments,
            selected.result,
        ))
    }

    pub(super) fn unary_minus(&self, argument: &Expr) -> Result<TypedNode, SQLError> {
        let value = self.encode(argument, None)?;
        if let Expr::Literal(literal) = argument {
            let negated = crate::expr::negate_value(literal, Some(&value.type_ref()?.sql_name()))?;
            return Ok(TypedNode {
                node: values::constant(&negated, value.type_ref()?)?,
                ty: value.ty,
            });
        }
        let ty = value
            .ty
            .as_ref()
            .ok_or_else(|| crate::type_resolution::ambiguous_prefix_operator("-", "unknown"))?;
        let operator = unary_minus_catalog_entry(ty)?;
        let value = Self::coerce(
            value,
            &operator.operand_type,
            CoercionForm::CoerceImplicitCast,
        )?;
        Ok(operator_node(
            operator.oid,
            operator.function_oid,
            [value],
            operator.operand_type,
        ))
    }

    pub(super) fn array(
        &self,
        elements: &[Expr],
        expected: Option<&ColumnType>,
    ) -> Result<TypedNode, SQLError> {
        let ty = self
            .expression_type(&Expr::Array(elements.to_vec()))?
            .or_else(|| expected.cloned());
        let Some(ColumnType::Array(element)) = &ty else {
            return Err(SQLError::TypeMismatch(
                "cannot determine type of empty array".into(),
            ));
        };
        self.array_typed(elements, element)
    }

    fn array_typed(&self, elements: &[Expr], element: &ColumnType) -> Result<TypedNode, SQLError> {
        let ty = ColumnType::Array(Box::new(element.clone()));
        let mut leaf = element;
        while let ColumnType::Array(nested) = leaf {
            leaf = nested;
        }
        let elements = elements
            .iter()
            .map(|expression| {
                self.encode(expression, Some(element))
                    .map(|value| value.node.into())
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(TypedNode {
            node: Node::new(
                "ARRAYEXPR",
                [
                    ("array_typeid", pg_type_oid(&ty).into()),
                    ("array_collid", pg_type_collation_oid(&ty).into()),
                    ("element_typeid", pg_type_oid(leaf).into()),
                    (
                        "elements",
                        if elements.is_empty() {
                            Field::Null
                        } else {
                            Field::List(elements)
                        },
                    ),
                    ("multidims", matches!(element, ColumnType::Array(_)).into()),
                    ("list_start", (-1).into()),
                    ("list_end", (-1).into()),
                    ("location", (-1).into()),
                ],
            ),
            ty: Some(ty),
        })
    }

    fn array_signature(
        &self,
        token: &str,
        selected: Option<std::num::NonZeroU32>,
        left: Option<&ColumnType>,
        element: &ColumnType,
    ) -> Result<ScalarArrayOperator, SQLError> {
        use crate::type_resolution::BinaryOperatorInput;
        let resolver = self.context.types;
        let control = uqa_core::memory::ProductionControl::uncontrolled();
        let signature = if let Some(oid) = selected {
            let row = resolver
                .and_then(|resolver| resolver.enum_labels())
                .and_then(|catalog| catalog.value_operator(oid.get()))
                .ok_or_else(|| {
                    SQLError::Internal(format!("cache lookup failed for operator {oid}"))
                })?;
            BinaryOperatorInput::declared_signature(row, resolver, &control)?
        } else {
            BinaryOperatorInput::quantified(token, left, Some(element), resolver, &control)?
        };
        let [left, element, _] = signature
            .types
            .into_uncontrolled()
            .expect("node tree operands");
        let (operator, procedure) = if let Some((oid, function)) = signature.declared {
            (i64::from(oid.get()), i64::from(function.get()))
        } else {
            let entry = BinaryOperatorInput::from_token(token)
                .catalog_entry([&left, &element], &control)?;
            (entry.oid, entry.function_oid)
        };
        Ok(ScalarArrayOperator {
            operator,
            procedure,
            left,
            element,
        })
    }

    pub(super) fn scalar_array(
        &self,
        token: &str,
        binding: &crate::ast::FunctionBinding,
        lhs: &Expr,
        rhs: &Expr,
        use_or: bool,
    ) -> Result<TypedNode, SQLError> {
        let op = if let Some(selected) = binding.array_operator() {
            let control = uqa_core::memory::ProductionControl::uncontrolled();
            let catalog = self.context.types.and_then(|r| r.enum_labels());
            let input = |oid| {
                crate::expr::type_by_oid_with_control(oid, catalog, &control)
                    .map(|ty| ty.into_uncontrolled().expect("uncontrolled array input"))
            };
            let row = crate::catalog::operators::builtin_operator(selected.oid.get()).ok_or_else(
                || SQLError::Internal(format!("cache lookup failed for operator {}", selected.oid)),
            )?;
            ScalarArrayOperator {
                operator: i64::from(row.oid),
                procedure: i64::from(row.function),
                left: input(selected.left)?,
                element: input(selected.right)?,
            }
        } else {
            let left = self.expression_type(lhs)?;
            let right = self.expression_type(rhs)?;
            let Some(ColumnType::Array(element)) = &right else {
                return Err(SQLError::TypeMismatch(
                    "op ANY/ALL (array) requires array on right side".into(),
                ));
            };
            self.array_signature(token, binding.operator_oid(), left.as_ref(), element)?
        };
        let lhs = self.encode(lhs, Some(&op.left))?;
        let rhs = self.encode(rhs, Some(&ColumnType::Array(Box::new(op.element.clone()))))?;
        Ok(op.node(lhs, rhs, use_or))
    }

    pub(super) fn in_list(
        &self,
        lhs: &Expr,
        list: &[Expr],
        negated: bool,
    ) -> Result<TypedNode, SQLError> {
        let op = if negated {
            BinaryOp::NotEqual
        } else {
            BinaryOp::Equal
        };
        let (variables, plain): (Vec<_>, Vec<_>) = list.iter().partition(|expression| {
            self.context.domain_value.is_none()
                && expression.any_node(&|node| {
                    matches!(node, Expr::Column(_) | Expr::QualifiedColumn { .. })
                })
        });
        let mut conditions = Vec::new();
        let mut remaining = variables;
        if plain.len() > 1 {
            let mut element = self.expression_type(lhs)?;
            for expression in &plain {
                if let Some(ty) = self.expression_type(expression)? {
                    element = Some(match element {
                        Some(previous) => common_type(&previous, &ty)?,
                        None => ty,
                    });
                }
            }
            let element = element.unwrap_or(ColumnType::Text);
            let values = plain.into_iter().cloned().collect::<Vec<_>>();
            let op = self.array_signature(
                op.sql(),
                None,
                self.expression_type(lhs)?.as_ref(),
                &element,
            )?;
            let array = self.array_typed(&values, &op.element)?;
            let lhs = self.encode(lhs, Some(&op.left))?;
            conditions.push(op.node(lhs, array, !negated));
        } else {
            remaining.splice(0..0, plain);
        }
        for rhs in remaining {
            conditions.push(self.binary(op, lhs, rhs)?);
        }
        if conditions.len() == 1 {
            return Ok(conditions.remove(0));
        }
        if conditions.is_empty() {
            return Err(SQLError::Internal("empty IN expression".into()));
        }
        Ok(TypedNode {
            node: Node::new(
                "BOOLEXPR",
                [
                    (
                        "boolop",
                        Field::Atom(if negated { "and" } else { "or" }.into()),
                    ),
                    (
                        "args",
                        Field::List(
                            conditions
                                .into_iter()
                                .map(|value| value.node.into())
                                .collect(),
                        ),
                    ),
                    ("location", (-1).into()),
                ],
            ),
            ty: Some(ColumnType::Boolean),
        })
    }

    pub(super) fn typed_binary(
        op: BinaryOp,
        lhs: TypedNode,
        rhs: TypedNode,
    ) -> Result<TypedNode, SQLError> {
        let [left, right, result] = binary_operator_types(op, lhs.ty.as_ref(), rhs.ty.as_ref())?;
        let identity = binary_operator_catalog_entry(op, [&left, &right])?;
        let arguments = [
            Self::coerce(lhs, &left, CoercionForm::CoerceImplicitCast)?,
            Self::coerce(rhs, &right, CoercionForm::CoerceImplicitCast)?,
        ];
        Ok(operator_node(
            identity.oid,
            identity.function_oid,
            arguments,
            result,
        ))
    }
}

struct ScalarArrayOperator {
    operator: i64,
    procedure: i64,
    left: ColumnType,
    element: ColumnType,
}

impl ScalarArrayOperator {
    fn node(self, lhs: TypedNode, rhs: TypedNode, use_or: bool) -> TypedNode {
        TypedNode {
            node: Node::new(
                "SCALARARRAYOPEXPR",
                [
                    ("opno", self.operator.into()),
                    ("opfuncid", self.procedure.into()),
                    ("hashfuncid", 0.into()),
                    ("negfuncid", 0.into()),
                    ("useOr", use_or.into()),
                    ("inputcollid", 0.into()),
                    ("args", Field::List(vec![lhs.node.into(), rhs.node.into()])),
                    ("location", (-1).into()),
                ],
            ),
            ty: Some(ColumnType::Boolean),
        }
    }
}
