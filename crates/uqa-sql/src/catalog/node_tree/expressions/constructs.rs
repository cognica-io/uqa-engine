//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Parser-owned conditional and quantified expressions retain their node kinds.

use super::{
    values, BinaryOp, ColumnType, Encoder, Expr, Field, FunctionBinding, Node, SQLError, TypedNode,
};
use crate::ast::FunctionDispatch;
use crate::catalog::type_metadata::{pg_type_collation_oid, pg_type_modifier, pg_type_oid};
use uqa_core::Value;

impl Encoder<'_> {
    pub(super) fn null_test(
        &self,
        expression: &Expr,
        negated: bool,
    ) -> Result<TypedNode, SQLError> {
        let (argument, is_row) = self.uncoerced_input(expression)?;
        Ok(TypedNode {
            node: Node::new(
                "NULLTEST",
                [
                    ("arg", argument.into()),
                    ("nulltesttype", i64::from(negated).into()),
                    ("argisrow", is_row.into()),
                    ("location", (-1).into()),
                ],
            ),
            ty: Some(ColumnType::Boolean),
        })
    }

    pub(super) fn construct(
        &self,
        expression: &Expr,
        name: &str,
        binding: Option<&FunctionBinding>,
        args: &[Expr],
    ) -> Result<Option<TypedNode>, SQLError> {
        if let Some(value) = binding.and_then(FunctionBinding::sql_value) {
            return Ok(Some(sql_value(value)));
        }
        if let Some(value) = self.array_construct(binding, args)? {
            return Ok(Some(value));
        }
        if binding
            .and_then(|binding| binding.dispatch)
            .is_some_and(FunctionDispatch::is_concatenation)
        {
            return self.concatenation(args).map(Some);
        }
        if let Some(kind) = crate::ast::ConditionalExpression::for_call(name, binding) {
            return if kind == crate::ast::ConditionalExpression::NullIf {
                self.null_if(args).map(Some)
            } else {
                self.coalesce_or_minmax(expression, kind, args).map(Some)
            };
        }
        match binding.and_then(|binding| binding.dispatch) {
            Some(FunctionDispatch::XMLParse {
                document,
                preserve_whitespace,
            }) => {
                return self
                    .xml_parse(args, document, preserve_whitespace)
                    .map(Some);
            }
            Some(
                dispatch @ (FunctionDispatch::Pattern { .. }
                | FunctionDispatch::JSONExtract { .. }
                | FunctionDispatch::Range { .. }
                | FunctionDispatch::DeclaredRange { .. }),
            ) if !binding.is_some_and(FunctionBinding::is_range_predicate_call) => {
                return dispatch
                    .infix_symbol()
                    .map(|symbol| self.named_binary_operator(symbol, args))
                    .transpose();
            }
            Some(FunctionDispatch::FieldSelect) => {
                return self
                    .field_select(binding.expect("field selection dispatch"), args)
                    .map(Some)
            }
            Some(FunctionDispatch::BooleanTest(test)) => {
                return self.boolean_test(args, test).map(Some);
            }
            Some(FunctionDispatch::ValueNullTest { negated }) => {
                return self.value_null_test(args, negated).map(Some);
            }
            Some(FunctionDispatch::CatalogBinary) => {
                return self.named_binary_operator(name, args).map(Some);
            }
            Some(FunctionDispatch::NumericOperator(operator)) => {
                return self.numeric_operator(operator, args).map(Some);
            }
            Some(FunctionDispatch::AnyOperator | FunctionDispatch::AllOperator) => {
                return self
                    .quantified_operator(args, binding.expect("array comparison"))
                    .map(Some);
            }
            Some(dispatch @ (FunctionDispatch::DistinctNot | FunctionDispatch::RowDistinct)) => {
                return self.distinct_boolean(dispatch, args).map(Some);
            }
            Some(dispatch @ (FunctionDispatch::IsDistinct | FunctionDispatch::ValueIsDistinct)) => {
                return self.distinct_expression(dispatch, args).map(Some);
            }
            Some(_) => return Ok(None),
            None => {}
        }
        if binding.is_some_and(|binding| binding.object_id.is_some()) {
            return Ok(None);
        }
        use crate::catalog::operators::CollectionOperator;
        use crate::catalog::operators::ScalarOperator;
        let symbol = CollectionOperator::from_call(name, binding)
            .map(CollectionOperator::symbol)
            .or_else(|| {
                let adjacent = ScalarOperator::Adjacent;
                binding
                    .map_or_else(
                        || name == adjacent.label(),
                        |bound| bound.scalar_operator() == Some(adjacent),
                    )
                    .then(|| adjacent.symbol())
            });
        if let Some(symbol) = symbol {
            return self.named_binary_operator(symbol, args).map(Some);
        }
        Ok(None)
    }

    fn distinct_expression(
        &self,
        dispatch: FunctionDispatch,
        args: &[Expr],
    ) -> Result<TypedNode, SQLError> {
        let [lhs, rhs] = args else {
            return Err(SQLError::Internal("invalid distinct operands".into()));
        };
        if dispatch == FunctionDispatch::IsDistinct {
            if let Some(value) = self.row_distinct(lhs, rhs)? {
                return Ok(value);
            }
        }
        let mut value = self.scalar_binary(BinaryOp::Equal, lhs, rhs)?;
        value.node.kind = "DISTINCTEXPR".into();
        Ok(value)
    }

    fn distinct_boolean(
        &self,
        dispatch: FunctionDispatch,
        args: &[Expr],
    ) -> Result<TypedNode, SQLError> {
        let expression = if dispatch == FunctionDispatch::DistinctNot {
            let [argument] = args else {
                return Err(SQLError::Internal("invalid distinct negation".into()));
            };
            Expr::Not(Box::new(argument.clone()))
        } else {
            Expr::Or(args.to_vec())
        };
        self.encode(&expression, Some(&ColumnType::Boolean))
    }

    fn coalesce_or_minmax(
        &self,
        expression: &Expr,
        kind: crate::ast::ConditionalExpression,
        args: &[Expr],
    ) -> Result<TypedNode, SQLError> {
        let ty = self
            .expression_type(expression)?
            .unwrap_or(ColumnType::Text);
        let arguments = args
            .iter()
            .map(|arg| self.encode(arg, Some(&ty)).map(|value| value.node.into()))
            .collect::<Result<Vec<_>, _>>()?;
        let node = if kind == crate::ast::ConditionalExpression::Coalesce {
            return Ok(TypedNode::coalesce(ty, arguments));
        } else {
            Node::new(
                "MINMAXEXPR",
                [
                    ("minmaxtype", pg_type_oid(&ty).into()),
                    ("minmaxcollid", pg_type_collation_oid(&ty).into()),
                    ("inputcollid", 0.into()),
                    (
                        "op",
                        i64::from(kind == crate::ast::ConditionalExpression::Least).into(),
                    ),
                    ("args", Field::List(arguments)),
                    ("location", (-1).into()),
                ],
            )
        };
        Ok(TypedNode { node, ty: Some(ty) })
    }

    fn quantified_operator(
        &self,
        args: &[Expr],
        binding: &FunctionBinding,
    ) -> Result<TypedNode, SQLError> {
        let [lhs, rhs, Expr::Literal(Value::Str(operator))] = args else {
            return Err(SQLError::Internal(
                "invalid quantified operator arguments".into(),
            ));
        };
        self.scalar_array(
            operator,
            binding,
            lhs,
            rhs,
            binding.dispatch == Some(FunctionDispatch::AnyOperator),
        )
    }

    fn xml_parse(
        &self,
        args: &[Expr],
        document: bool,
        preserve_whitespace: bool,
    ) -> Result<TypedNode, SQLError> {
        let [input] = args else {
            return Err(SQLError::Internal("invalid XMLPARSE input".into()));
        };
        let argument = Self::coerce_assignment(self.encode(input, None)?, &ColumnType::Text)?;
        let whitespace = values::constant(&Value::Bool(preserve_whitespace), &ColumnType::Boolean)?;
        let ty = ColumnType::XML;
        Ok(TypedNode {
            node: Node::new(
                "XMLEXPR",
                [
                    ("op", crate::catalog::node_tree::XML_PARSE_OPERATION.into()),
                    ("name", Field::Null),
                    ("named_args", Field::Null),
                    ("arg_names", Field::Null),
                    (
                        "args",
                        Field::List(vec![argument.node.into(), whitespace.into()]),
                    ),
                    ("xmloption", i64::from(!document).into()),
                    ("indent", false.into()),
                    ("type", pg_type_oid(&ty).into()),
                    ("typmod", pg_type_modifier(&ty).into()),
                    ("location", (-1).into()),
                ],
            ),
            ty: Some(ty),
        })
    }

    fn boolean_test(
        &self,
        args: &[Expr],
        test: crate::ast::BooleanTest,
    ) -> Result<TypedNode, SQLError> {
        let [argument] = args else {
            return Err(SQLError::Internal("Boolean test takes one input".into()));
        };
        crate::type_resolution::boolean::require_argument_type(
            self.expression_type(argument)?.as_ref(),
            test.label(),
            self.context.types,
        )?;
        let argument = self.encode(argument, Some(&ColumnType::Boolean))?;
        Ok(TypedNode {
            node: Node::new(
                "BOOLEANTEST",
                [
                    ("arg", argument.node.into()),
                    ("booltesttype", test.catalog_code().into()),
                    ("location", (-1).into()),
                ],
            ),
            ty: Some(ColumnType::Boolean),
        })
    }

    fn value_null_test(&self, args: &[Expr], negated: bool) -> Result<TypedNode, SQLError> {
        let [argument] = args else {
            return Err(SQLError::Internal("invalid outer NULL test".into()));
        };
        let (argument, _) = self.uncoerced_input(argument)?;
        Ok(TypedNode {
            node: Node::new(
                "NULLTEST",
                [
                    ("arg", argument.into()),
                    ("nulltesttype", i64::from(negated).into()),
                    ("argisrow", false.into()),
                    ("location", (-1).into()),
                ],
            ),
            ty: Some(ColumnType::Boolean),
        })
    }

    fn null_if(&self, args: &[Expr]) -> Result<TypedNode, SQLError> {
        let [lhs, rhs] = args else {
            return Err(SQLError::Internal("invalid NULLIF operands".into()));
        };
        let types = [self.expression_type(lhs)?, self.expression_type(rhs)?];
        let [left, right, _] = crate::type_resolution::binary_operator_types(
            BinaryOp::Equal,
            types[0].as_ref(),
            types[1].as_ref(),
        )?;
        let identity = crate::type_resolution::binary_operator_catalog_entry(
            BinaryOp::Equal,
            [&left, &right],
        )?;
        let left = self.encode(lhs, Some(&left))?;
        let right = self.encode(rhs, Some(&right))?;
        let result = left.type_ref()?.clone();
        let mut value =
            super::operator_node(identity.oid, identity.function_oid, [left, right], result);
        value.node.kind = "NULLIFEXPR".into();
        Ok(value)
    }

    pub(super) fn case(
        &self,
        expression: &Expr,
        base: Option<&Expr>,
        when: &[(Expr, Expr)],
        otherwise: Option<&Expr>,
    ) -> Result<TypedNode, SQLError> {
        let ty = self
            .expression_type(expression)?
            .unwrap_or(ColumnType::Text);
        let base = base.map(|base| self.encode(base, None)).transpose()?;
        let mut arguments = Vec::new();
        for (condition, result) in when {
            let condition = if let Some(base) = &base {
                let test = TypedNode {
                    node: Node::new(
                        "CASETESTEXPR",
                        [
                            ("typeId", pg_type_oid(base.type_ref()?).into()),
                            ("typeMod", pg_type_modifier(base.type_ref()?).into()),
                            ("collation", pg_type_collation_oid(base.type_ref()?).into()),
                        ],
                    ),
                    ty: base.ty.clone(),
                };
                let condition = self.encode(condition, base.ty.as_ref())?;
                Self::typed_binary(BinaryOp::Equal, test, condition)?
            } else {
                self.encode(condition, Some(&ColumnType::Boolean))?
            };
            let result = self.encode(result, Some(&ty))?;
            arguments.push(
                Node::new(
                    "CASEWHEN",
                    [
                        ("expr", condition.node.into()),
                        ("result", result.node.into()),
                        ("location", (-1).into()),
                    ],
                )
                .into(),
            );
        }
        let otherwise = match otherwise {
            Some(expression) => self.encode(expression, Some(&ty))?.node,
            None => values::constant(&Value::Null, &ty)?,
        };
        Ok(TypedNode {
            node: Node::new(
                "CASEEXPR",
                [
                    ("casetype", pg_type_oid(&ty).into()),
                    ("casecollid", pg_type_collation_oid(&ty).into()),
                    ("arg", base.map_or(Field::Null, |value| value.node.into())),
                    ("args", Field::List(arguments)),
                    ("defresult", otherwise.into()),
                    ("location", (-1).into()),
                ],
            ),
            ty: Some(ty),
        })
    }
}

impl TypedNode {
    pub(super) fn coalesce(ty: ColumnType, arguments: Vec<Field>) -> Self {
        let node = Node::new(
            "COALESCEEXPR",
            [
                ("coalescetype", pg_type_oid(&ty).into()),
                ("coalescecollid", pg_type_collation_oid(&ty).into()),
                ("args", Field::List(arguments)),
                ("location", (-1).into()),
            ],
        );
        Self { node, ty: Some(ty) }
    }
}

fn sql_value(value: crate::ast::SQLValueExpression) -> TypedNode {
    let (op, modifier) = value.catalog();
    let ty = value.ty();
    TypedNode {
        node: Node::new(
            "SQLVALUEFUNCTION",
            [
                ("op", i64::from(op).into()),
                ("type", pg_type_oid(&ty).into()),
                ("typmod", i64::from(modifier).into()),
                ("location", (-1).into()),
            ],
        ),
        ty: Some(ty),
    }
}
