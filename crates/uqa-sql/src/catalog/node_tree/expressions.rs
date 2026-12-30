//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind catalog expression nodes to declared column and domain-value types.

mod age;
mod aggregates;
pub use age::{age_id_default, age_properties_default};
mod coercion;
mod collations;
mod constructs;
mod fields;
mod functions;
mod operators;
mod ranges;
mod routines;
mod rows;
mod schema;
mod subqueries;
mod subscripts;
pub use ranges::{ExpressionRelations, StoredRangeRelation};
pub use routines::{select_routine, CatalogRoutineKind, RoutineDeclaration};
pub use schema::{ColumnReference, ExpressionReference, ExpressionSchema, VariableReference};

use self::subqueries::SubqueryInput;
use super::{values, Field, Node};
use crate::ast::{BinaryOp, Expr, FunctionBinding, RoutineInvocationBinding};
use crate::catalog::type_metadata::{pg_type_collation_oid, pg_type_modifier, pg_type_oid};
use crate::type_resolution::{
    common_context_expression_type, named_binary_operator_catalog_entry, BinaryOperatorInput,
    FunctionTypeResolver, RoutineCallDescriptor,
};
use crate::{ColumnType, SQLError};
use pg_query::protobuf::CoercionForm;

pub struct RoutineIdentity {
    pub oid: i64,
    pub invocation: RoutineInvocationBinding,
    pub result_type: ColumnType,
    pub returns_set: bool,
    pub aggregate: Option<crate::catalog::aggregates::AggregateSignature>,
}

pub trait ExpressionRoutines {
    fn resolve(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
        call: RoutineCallDescriptor<'_>,
    ) -> Result<RoutineIdentity, SQLError>;
}

pub struct ExpressionContext<'a> {
    pub schema: &'a dyn ExpressionSchema,
    pub domain_value: Option<&'a ColumnType>,
    pub types: Option<&'a dyn FunctionTypeResolver>,
    pub routines: &'a dyn ExpressionRoutines,
}

struct Encoder<'a> {
    context: &'a ExpressionContext<'a>,
    relations: Option<&'a dyn ExpressionRelations>,
    has_sublinks: std::cell::Cell<bool>,
    has_set_calls: std::cell::Cell<bool>,
}

struct TypedNode {
    node: Node,
    /// `None` retains the non-literal `PostgreSQL` unknown result identity until a context selects a cast.
    ty: Option<ColumnType>,
}

impl TypedNode {
    fn type_ref(&self) -> Result<&ColumnType, SQLError> {
        self.ty
            .as_ref()
            .ok_or_else(|| super::invalid("expected a selected expression type"))
    }
}

impl ExpressionContext<'_> {
    fn encoder(&self) -> Encoder<'_> {
        Encoder {
            context: self,
            relations: None,
            has_sublinks: std::cell::Cell::new(false),
            has_set_calls: std::cell::Cell::new(false),
        }
    }

    pub fn check(&self, expression: &Expr) -> Result<Node, SQLError> {
        self.expression(expression, Some(&ColumnType::Boolean))
    }

    /// Encode a retained expression with the type selected by its declaration, if any.
    pub fn expression(
        &self,
        expression: &Expr,
        expected: Option<&ColumnType>,
    ) -> Result<Node, SQLError> {
        self.encode_expression(expression, expected, None)
    }

    /// Encode a stored expression with the relation descriptors from its catalog snapshot.
    pub fn expression_with_relations(
        &self,
        expression: &Expr,
        expected: Option<&ColumnType>,
        relations: &dyn ExpressionRelations,
    ) -> Result<Node, SQLError> {
        self.encode_expression(expression, expected, Some(relations))
    }

    fn encode_expression(
        &self,
        expression: &Expr,
        expected: Option<&ColumnType>,
        relations: Option<&dyn ExpressionRelations>,
    ) -> Result<Node, SQLError> {
        let encoder = Encoder {
            relations,
            ..self.encoder()
        };
        let mut value = encoder.encode(expression, expected)?;
        collations::assign(&mut value.node)?;
        Ok(value.node)
    }

    /// Defaults use assignment coercion, whose cast set is broader than implicit expression coercion.
    pub fn assignment(&self, expression: &Expr, target: &ColumnType) -> Result<Node, SQLError> {
        let encoder = self.encoder();
        let unknown = encoder.expression_type(expression)?.is_none();
        let input_type = target.without_type_modifiers();
        let value = encoder.encode(expression, unknown.then_some(&input_type))?;
        let mut value = Encoder::coerce_assignment(value, target)?;
        collations::assign(&mut value.node)?;
        Ok(value.node)
    }
}

impl Encoder<'_> {
    fn expression_type(&self, expression: &Expr) -> Result<Option<ColumnType>, SQLError> {
        let plan = crate::plan::ExpressionPlan::lower(expression.clone());
        self.scalar_type(&plan.scalar, &plan.subqueries)
    }

    fn encode(
        &self,
        expression: &Expr,
        expected: Option<&ColumnType>,
    ) -> Result<TypedNode, SQLError> {
        if let Some(clause) = crate::catalog::collations::expression::ast_clause(expression)? {
            return self.collated_expression(clause, expected);
        }
        let value = match expression {
            Expr::Column(column) => self.column(column, None)?,
            Expr::QualifiedColumn { qualifier, column } => self.column(column, Some(qualifier))?,
            Expr::QualifiedStar(qualifier) => self.whole_row(qualifier)?,
            Expr::Literal(value) => self.literal(expression, value, expected)?,
            Expr::RetainedLiteral(literal) => self.encode(&literal.materialize()?, expected)?,
            Expr::TypedLiteral {
                value,
                ty,
                composite_source,
                collation_oid,
            } => self.retained_constant(
                value,
                self.resolve_type(ty)?,
                composite_source.as_deref(),
                *collation_oid,
            )?,
            Expr::Binary { op, lhs, rhs } => self.binary(*op, lhs, rhs)?,
            Expr::UnaryMinus(argument) => self.unary_minus(argument)?,
            Expr::ScalarSubquery(query) => self.sublink(SubqueryInput::Scalar, query)?,
            Expr::ArraySubquery(query) => self.sublink(SubqueryInput::Array, query)?,
            Expr::Exists { body, negated } => self.exists_sublink(body, *negated)?,
            Expr::Array(elements) => self.array(elements, expected)?,
            Expr::Row(elements) => self.row(elements)?,
            Expr::CompositeRow { items, binding } => self.stored_row(items, binding)?,
            Expr::InList {
                expr,
                list,
                negated,
            } => self.in_list(expr, list, *negated)?,
            Expr::InSubquery {
                expr,
                body,
                negated,
            } => self.membership_sublink(expr, body, *negated)?,
            Expr::QuantifiedSubquery {
                expr,
                body,
                operator,
                quantifier,
                test,
            } => self.comparison_sublink(
                expr,
                body,
                crate::type_resolution::BinaryOperatorInput::from_parts(operator)?,
                Some(*quantifier),
                test.as_deref(),
            )?,
            Expr::Case {
                base,
                when,
                else_branch,
            } => self.case(expression, base.as_deref(), when, else_branch.as_deref())?,
            Expr::And(items) => self.boolean("and", items)?,
            Expr::Or(items) => self.boolean("or", items)?,
            Expr::Not(item) => self.boolean("not", std::slice::from_ref(item.as_ref()))?,
            Expr::IsNull { expr, negated } => self.null_test(expr, *negated)?,
            Expr::Between { expr, low, high } => {
                let low = self.binary(BinaryOp::GreaterEqual, expr, low)?;
                let high = self.binary(BinaryOp::LessEqual, expr, high)?;
                boolean_node("and", vec![low.node.into(), high.node.into()])
            }
            Expr::Func {
                name,
                binding,
                args,
                distinct,
                order_by,
                order_syntax,
                filter,
            } => self.function(
                expression,
                functions::Call {
                    name,
                    binding: binding.as_ref(),
                    arguments: args,
                    distinct: *distinct,
                    order: order_by,
                    syntax: *order_syntax,
                    filter: filter.as_deref(),
                },
            )?,
            Expr::Cast { expr, ty, implicit } => self.cast_expression(expr, ty, *implicit)?,
            _ => {
                return Err(SQLError::Unsupported(
                    "catalog expression node encoding for this expression".into(),
                ))
            }
        };
        if let Some(ty) = expected {
            Self::coerce(value, ty, CoercionForm::CoerceImplicitCast)
        } else {
            Ok(value)
        }
    }

    fn literal(
        &self,
        expression: &Expr,
        value: &uqa_core::Value,
        expected: Option<&ColumnType>,
    ) -> Result<TypedNode, SQLError> {
        let source = self.expression_type(expression)?;
        let ty = source
            .as_ref()
            .or(expected)
            .cloned()
            .unwrap_or(ColumnType::Text);
        let value = if source.is_none() {
            if let Some(value) = crate::expr::enums::fold_unknown_literal(
                self.context
                    .types
                    .and_then(FunctionTypeResolver::enum_labels),
                value,
                &ty,
            )? {
                value
            } else if let uqa_core::Value::Str(text) = value {
                if crate::expr::requires_catalog_constant_input(&ty) {
                    self.context
                        .types
                        .and_then(FunctionTypeResolver::catalog_input_functions)
                        .ok_or_else(|| {
                            SQLError::Internal("catalog input functions are unavailable".into())
                        })?
                        .read_unknown_input(text, &ty)?
                } else {
                    crate::type_resolution::coerce_common_context_value(
                        value.clone(),
                        None,
                        Some(&ty),
                    )?
                }
            } else {
                crate::type_resolution::coerce_common_context_value(value.clone(), None, Some(&ty))?
            }
        } else {
            crate::type_resolution::coerce_common_context_value(
                value.clone(),
                source.as_ref(),
                Some(&ty),
            )?
        };
        self.constant(&value, ty, None)
    }

    fn constant(
        &self,
        value: &uqa_core::Value,
        ty: ColumnType,
        source: Option<&crate::expr::composites::CompositeConstantSource>,
    ) -> Result<TypedNode, SQLError> {
        Ok(TypedNode {
            node: values::constant_with_source(
                value,
                &ty,
                source,
                self.context
                    .types
                    .and_then(FunctionTypeResolver::composite_types),
            )?,
            ty: Some(ty),
        })
    }

    fn retained_constant(
        &self,
        value: &uqa_core::Value,
        ty: ColumnType,
        source: Option<&crate::expr::composites::CompositeConstantSource>,
        collation: Option<u32>,
    ) -> Result<TypedNode, SQLError> {
        let mut value = self.constant(value, ty, source)?;
        if let Some(oid) = collation {
            crate::catalog::collations::expression::validate_literal_collation(
                value.ty.as_ref(),
                Some(oid),
            )?;
            value
                .node
                .fields
                .iter_mut()
                .find(|(name, _)| name == "constcollid")
                .expect("constant collation")
                .1 = i64::from(oid).into();
        }
        Ok(value)
    }

    fn resolve_type(&self, name: &str) -> Result<ColumnType, SQLError> {
        if let Some(resolver) = self.context.types {
            if let Some(ty) = resolver.resolve_type_name(name)? {
                return Ok(ty);
            }
        }
        ColumnType::from_sql_name(name)
    }

    fn column(&self, name: &str, qualifier: Option<&str>) -> Result<TypedNode, SQLError> {
        if let Some(ty) = self.context.domain_value {
            if name != "value" || qualifier.is_some() {
                return Err(SQLError::UnknownColumn(name.into()));
            }
            return Ok(TypedNode {
                node: Node::new(
                    "COERCETODOMAINVALUE",
                    [
                        ("typeId", pg_type_oid(ty).into()),
                        ("typeMod", pg_type_modifier(ty).into()),
                        ("collation", pg_type_collation_oid(ty).into()),
                        ("location", (-1).into()),
                    ],
                ),
                ty: Some(ty.clone()),
            });
        }
        self.reference(name, qualifier, false)
    }

    fn whole_row(&self, qualifier: &str) -> Result<TypedNode, SQLError> {
        self.reference(qualifier, None, true)
    }

    fn reference(
        &self,
        name: &str,
        qualifier: Option<&str>,
        whole_row: bool,
    ) -> Result<TypedNode, SQLError> {
        match self
            .context
            .schema
            .expression_reference(name, qualifier, whole_row)?
        {
            ExpressionReference::Variable(variable) => Ok(Self::variable(variable)),
            ExpressionReference::Row(columns) => {
                let (names, arguments) = columns
                    .into_iter()
                    .map(|(name, variable)| {
                        (
                            Field::StringValue(name.to_owned()),
                            Self::variable(variable).node.into(),
                        )
                    })
                    .unzip();
                Ok(TypedNode::record(arguments, names))
            }
        }
    }

    fn variable(variable: schema::VariableReference<'_>) -> TypedNode {
        let column = variable.column;
        let ty = column.ty;
        let ordinal = column.attribute_number;
        let (syntax_range, syntax_column) = variable.syntactic.unwrap_or((variable.range, ordinal));
        TypedNode {
            node: Node::new(
                "VAR",
                [
                    ("varno", variable.range.into()),
                    ("varattno", ordinal.into()),
                    ("vartype", pg_type_oid(ty).into()),
                    ("vartypmod", pg_type_modifier(ty).into()),
                    ("varcollid", column.collation_oid.into()),
                    (
                        "varnullingrels",
                        ranges::bitmap(variable.nulling_relations.iter().copied()),
                    ),
                    ("varlevelsup", variable.levels_up.into()),
                    ("varreturningtype", 0.into()),
                    ("varnosyn", syntax_range.into()),
                    ("varattnosyn", syntax_column.into()),
                    ("location", (-1).into()),
                ],
            ),
            ty: Some(ty.clone()),
        }
    }

    fn binary(&self, op: BinaryOp, lhs: &Expr, rhs: &Expr) -> Result<TypedNode, SQLError> {
        if let (Expr::Row(_), Expr::ScalarSubquery(query)) = (lhs, rhs) {
            return self.comparison_sublink(lhs, query, op.into(), None, None);
        }
        if let (Expr::Row(left), Expr::Row(right)) = (lhs, rhs) {
            return self.row_comparison(op, left, right);
        }
        self.scalar_binary(op, lhs, rhs)
    }

    fn scalar_binary(&self, op: BinaryOp, lhs: &Expr, rhs: &Expr) -> Result<TypedNode, SQLError> {
        self.bound_binary(op.into(), lhs, rhs)
    }

    fn bound_binary(
        &self,
        op: BinaryOperatorInput<'_>,
        lhs: &Expr,
        rhs: &Expr,
    ) -> Result<TypedNode, SQLError> {
        // The operator is already bound. The database catalog supplies type
        // relationships without reopening overload selection on the search path.
        let [left, right, result] = op
            .native_types(
                self.expression_type(lhs)?.as_ref(),
                self.expression_type(rhs)?.as_ref(),
                self.context.types,
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )?
            .into_uncontrolled()
            .expect("node tree operands");
        let identity = named_binary_operator_catalog_entry(op.name(), [&left, &right])?;
        let arguments = [
            self.encode(lhs, Some(&left))?,
            self.encode(rhs, Some(&right))?,
        ];
        Ok(operator_node(
            identity.oid,
            identity.function_oid,
            arguments,
            result,
        ))
    }

    fn boolean(&self, operator: &str, args: &[Expr]) -> Result<TypedNode, SQLError> {
        let args = args
            .iter()
            .map(|arg| {
                self.encode(arg, Some(&ColumnType::Boolean))
                    .map(|value| value.node.into())
            })
            .collect::<Result<_, _>>()?;
        Ok(boolean_node(operator, args))
    }
}

fn boolean_node(operator: &str, args: Vec<Field>) -> TypedNode {
    TypedNode {
        node: Node::new(
            "BOOLEXPR",
            [
                ("boolop", Field::Atom(operator.into())),
                ("args", Field::List(args)),
                ("location", (-1).into()),
            ],
        ),
        ty: Some(ColumnType::Boolean),
    }
}

fn operator_node(
    oid: i64,
    function_oid: i64,
    arguments: impl IntoIterator<Item = TypedNode>,
    result: ColumnType,
) -> TypedNode {
    let arguments: Vec<_> = arguments.into_iter().collect();
    TypedNode {
        node: Node::new(
            "OPEXPR",
            [
                ("opno", oid.into()),
                ("opfuncid", function_oid.into()),
                ("opresulttype", pg_type_oid(&result).into()),
                ("opretset", false.into()),
                ("opcollid", pg_type_collation_oid(&result).into()),
                ("inputcollid", 0.into()),
                (
                    "args",
                    Field::List(arguments.into_iter().map(|arg| arg.node.into()).collect()),
                ),
                ("location", (-1).into()),
            ],
        ),
        ty: Some(result),
    }
}
