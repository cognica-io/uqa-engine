//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Encode SELECT targets at their own query level, retaining each correlated attribute's physical origin.

use super::super::select::{native_discriminant, SubLinkType};
use super::ranges::RangeScope;
use super::{
    common_context_expression_type, ColumnType, Encoder, Field, Node, SQLError, TypedNode,
};
use crate::ast::{BinaryOp, Expr, Projection, Quantifier, SelectStmt};
use crate::plan::{ExpressionPlan, ProjectionPlan, QueryPlan, RelationalPlan};
use crate::semantics::scalar_subquery_target;
use crate::type_resolution::{BinaryOperatorInput, CallInputTypes};
use crate::ScalarExpr;
use pg_query::protobuf::CoercionForm;
use pg_query::protobuf::{CmdType, LimitOption, OverridingKind, QuerySource};
use uqa_core::memory::ProductionControl;

pub(super) enum SubqueryInput<'a> {
    Scalar,
    Array,
    Exists,
    Comparison {
        op: BinaryOperatorInput<'a>,
        test: Option<&'a crate::ir::BoundSubqueryTest>,
        left: &'a Expr,
        quantifier: Option<Quantifier>,
    },
}

impl Encoder<'_> {
    pub(super) fn exists_sublink(
        &self,
        query: &SelectStmt,
        negated: bool,
    ) -> Result<TypedNode, SQLError> {
        let link = self.sublink(SubqueryInput::Exists, query)?;
        Ok(if negated {
            super::boolean_node("not", vec![link.node.into()])
        } else {
            link
        })
    }

    pub(super) fn membership_sublink(
        &self,
        left: &Expr,
        query: &SelectStmt,
        negated: bool,
    ) -> Result<TypedNode, SQLError> {
        let (op, quantifier) = if negated {
            (BinaryOp::NotEqual, Quantifier::All)
        } else {
            (BinaryOp::Equal, Quantifier::Any)
        };
        self.comparison_sublink(left, query, op.into(), Some(quantifier), None)
    }

    pub(super) fn comparison_sublink(
        &self,
        left: &Expr,
        query: &SelectStmt,
        op: BinaryOperatorInput<'_>,
        quantifier: Option<Quantifier>,
        test: Option<&crate::ir::BoundSubqueryTest>,
    ) -> Result<TypedNode, SQLError> {
        self.sublink(
            SubqueryInput::Comparison {
                op,
                left,
                quantifier,
                test,
            },
            query,
        )
    }

    pub(super) fn scalar_type(
        &self,
        expression: &ScalarExpr,
        subqueries: &[QueryPlan],
    ) -> Result<Option<ColumnType>, SQLError> {
        let schema = self.context.schema;
        if subqueries.is_empty() {
            return common_context_expression_type(expression, schema, &[], self.context.types);
        }
        let mut outputs = Vec::new();
        expression.try_visit(&mut |node| {
            if let ScalarExpr::Binary { lhs, rhs, .. } = node {
                if lhs.row_subquery_operands(rhs).is_some() {
                    outputs.push((node, ColumnType::Boolean));
                    return Ok(false);
                }
            }
            if let ScalarExpr::ScalarSubquery(index) | ScalarExpr::ArraySubquery(index) = node {
                let query = subqueries.get(*index).ok_or_else(|| {
                    super::super::invalid("scalar subquery is outside its owning query")
                })?;
                let RelationalPlan::QueryBlock(block) = &query.root else {
                    return Err(SQLError::Unsupported("catalog subquery result type".into()));
                };
                let target = scalar_subquery_target(&block.projections)?;
                let frame = RangeScope::new(self, block.from.as_ref())?;
                let context = super::ExpressionContext {
                    schema: &frame,
                    ..*self.context
                };
                let child = Encoder {
                    relations: self.relations,
                    ..context.encoder()
                };
                let ty = child
                    .scalar_type(&target.expr, &block.subqueries)?
                    .unwrap_or(ColumnType::Text);
                let ty = if matches!(node, ScalarExpr::ArraySubquery(_)) {
                    ColumnType::Array(Box::new(ty))
                } else {
                    ty
                };
                outputs.push((node, ty));
            }
            Ok(true)
        })?;
        let observations = CallInputTypes::new_with_control(
            schema,
            outputs.iter().map(|(node, ty)| (*node, Some(ty))),
            &ProductionControl::uncontrolled(),
        )?;
        common_context_expression_type(expression, &*observations, &[], self.context.types)
    }

    pub(super) fn sublink(
        &self,
        input: SubqueryInput<'_>,
        query: &SelectStmt,
    ) -> Result<TypedNode, SQLError> {
        validate_subquery_clauses(query)?;
        let frame = RangeScope::new(self, query.from.as_ref())?;
        let context = super::ExpressionContext {
            schema: &frame,
            ..*self.context
        };
        let child = Encoder {
            relations: self.relations,
            ..context.encoder()
        };
        let targets = query
            .projections
            .iter()
            .enumerate()
            .map(|(index, projection)| child.target(projection, index))
            .collect::<Result<Vec<_>, _>>()?;
        let has_target_srfs = child.has_set_calls.get();
        let filter = query
            .r#where
            .as_ref()
            .map(|expr| {
                let mut value = child.encode(expr, Some(&ColumnType::Boolean))?;
                super::collations::assign(&mut value.node)?;
                Ok::<_, SQLError>(value.node.into())
            })
            .transpose()?
            .unwrap_or(Field::Null);
        let (kind, result_type, test, operator) = match input {
            SubqueryInput::Scalar => (
                SubLinkType::Scalar,
                scalar_subquery_target(&targets)?.1.clone(),
                Field::Null,
                Field::Null,
            ),
            SubqueryInput::Array => (
                SubLinkType::Array,
                ColumnType::Array(Box::new(scalar_subquery_target(&targets)?.1.clone())),
                Field::Null,
                Field::Null,
            ),
            SubqueryInput::Exists => (
                SubLinkType::Exists,
                ColumnType::Boolean,
                Field::Null,
                Field::Null,
            ),
            SubqueryInput::Comparison {
                op,
                left,
                quantifier,
                test,
            } => (
                quantifier.map_or(SubLinkType::RowComparison, SubLinkType::Quantified),
                ColumnType::Boolean,
                self.subquery_test(op, test, left, &targets)?.into(),
                Field::List(
                    op.schema()
                        .into_iter()
                        .chain([op.name()])
                        .map(|part| Field::StringValue(part.into()))
                        .collect(),
                ),
            ),
        };
        let has_sublinks = child.has_sublinks.get();
        let select = select_node(
            targets.into_iter().map(|(node, _)| node.into()).collect(),
            filter,
            frame,
            has_sublinks,
            has_target_srfs,
        )?;
        self.has_sublinks.set(true);
        Ok(TypedNode {
            node: Node::new(
                "SUBLINK",
                [
                    ("subLinkType", native_discriminant(kind.native())),
                    ("subLinkId", 0.into()),
                    ("testexpr", test),
                    ("operName", operator),
                    ("subselect", select.into()),
                    ("location", (-1).into()),
                ],
            ),
            ty: Some(result_type),
        })
    }

    fn subquery_test(
        &self,
        op: BinaryOperatorInput<'_>,
        test: Option<&crate::ir::BoundSubqueryTest>,
        left: &Expr,
        targets: &[(Node, ColumnType)],
    ) -> Result<Node, SQLError> {
        use super::rows::ComparisonField;
        let fields = self.subquery_comparison_fields(left)?;
        crate::type_resolution::row_comparison::validate_subquery_width(
            fields.len(),
            targets.len(),
        )?;
        if test.is_some_and(|selection| selection.operators().len() != fields.len()) {
            return Err(super::super::invalid(
                "stored subquery operator count differs from its fields",
            ));
        }
        let control = ProductionControl::uncontrolled();
        let comparisons =
            fields
                .into_iter()
                .zip(targets)
                .enumerate()
                .map(|(index, (field, (target, ty)))| {
                    let left_type = match &field {
                        ComparisonField::Expression(expr) => self.expression_type(expr)?,
                        ComparisonField::Converted(value) => value.ty.clone(),
                    };
                    let (entry, [left, right, result]) = if let Some(test) = test {
                        let oid = test.operators()[index];
                        let entry = crate::type_resolution::binary_operator_by_oid(i64::from(oid))
                            .ok_or_else(|| {
                                super::super::invalid("unknown stored subquery operator")
                            })?;
                        let types = entry.types_for_inputs(
                            [left_type.as_ref(), Some(ty)],
                            self.context
                                .types
                                .and_then(|resolver| resolver.enum_labels()),
                            &control,
                        )?;
                        (entry, types.into_parts().0)
                    } else {
                        let types = op
                            .types(left_type.as_ref(), Some(ty), self.context.types, &control)?
                            .into_parts()
                            .0;
                        let entry = op.catalog_entry([&types[0], &types[1]], &control)?;
                        (entry, types)
                    };
                    let argument = match field {
                        ComparisonField::Expression(expr) => self.encode(expr, Some(&left))?,
                        ComparisonField::Converted(value) => {
                            Self::coerce(value, &left, CoercionForm::CoerceImplicitCast)?
                        }
                    };
                    let parameter = Self::coerce(
                        target_parameter(target, ty)?,
                        &right,
                        CoercionForm::CoerceImplicitCast,
                    )?;
                    Ok(super::operator_node(
                        entry.oid,
                        entry.function_oid,
                        [argument, parameter],
                        result,
                    ))
                });
        Ok(Self::row_comparison_operators(comparisons)?.node)
    }

    fn target(
        &self,
        projection: &Projection,
        index: usize,
    ) -> Result<(Node, ColumnType), SQLError> {
        let label = projection.alias.clone().unwrap_or_else(|| {
            let plan = ExpressionPlan::lower(projection.expr.clone());
            crate::semantics::projection_label_at(&ProjectionPlan {
                expr: plan.scalar,
                alias: None,
            })
        });
        let mut value = self.encode(&projection.expr, None)?;
        if value.ty.is_none() {
            value = Self::coerce(value, &ColumnType::Text, CoercionForm::CoerceImplicitCast)?;
        }
        super::collations::assign(&mut value.node)?;
        let ty = value.type_ref()?.clone();
        let (relation, attribute) = if value.node.kind == "VAR" {
            let attribute = value.node.integer("varattno")?;
            let relation = match (&ty, attribute) {
                (ColumnType::Composite(row), 0) => Some(row.relation_oid),
                _ => self.context.schema.variable_relation_oid(
                    value.node.integer("varno")?,
                    attribute,
                    value.node.integer("varlevelsup")?,
                ),
            };
            relation.map_or((0, 0), |oid| (i64::from(oid), attribute))
        } else {
            (0, 0)
        };
        let ordinal = i64::try_from(index + 1)
            .map_err(|_| super::super::invalid("target ordinal overflow"))?;
        Ok((
            Node::new(
                "TARGETENTRY",
                [
                    ("expr", value.node.into()),
                    ("resno", ordinal.into()),
                    ("resname", Field::String(label)),
                    ("ressortgroupref", 0.into()),
                    ("resorigtbl", relation.into()),
                    ("resorigcol", attribute.into()),
                    ("resjunk", false.into()),
                ],
            ),
            ty,
        ))
    }
}

fn validate_subquery_clauses(query: &SelectStmt) -> Result<(), SQLError> {
    if !query.values.is_empty()
        || !query.with.is_empty()
        || query.set_op.is_some()
        || !query.windows.is_empty()
        || !query.group_by.is_empty()
        || !query.grouping_sets.is_empty()
        || query.group_distinct
        || query.having.is_some()
        || query.distinct
        || !query.distinct_on.is_empty()
        || !query.order_by.is_empty()
        || query.offset.is_some()
        || query.limit.is_some()
        || query.with_ties
        || !query.locking.is_empty()
    {
        return Err(SQLError::Unsupported("catalog subquery clauses".into()));
    }
    Ok(())
}

fn target_parameter(target: &Node, ty: &ColumnType) -> Result<TypedNode, SQLError> {
    use crate::catalog::type_metadata::{pg_type_modifier, pg_type_oid};
    let Field::Node(expression) = target.field("expr")? else {
        return Err(super::super::invalid("invalid subquery comparison target"));
    };
    Ok(TypedNode {
        node: Node::new(
            "PARAM",
            [
                (
                    "paramkind",
                    native_discriminant(pg_query::protobuf::ParamKind::ParamSublink),
                ),
                ("paramid", target.integer("resno")?.into()),
                ("paramtype", pg_type_oid(ty).into()),
                ("paramtypmod", pg_type_modifier(ty).into()),
                (
                    "paramcollid",
                    super::collations::result_oid(expression)?.into(),
                ),
                ("location", (-1).into()),
            ],
        ),
        ty: Some(ty.clone()),
    })
}

fn select_node(
    targets: Vec<Field>,
    filter: Field,
    ranges: RangeScope<'_>,
    has_sublinks: bool,
    has_target_srfs: bool,
) -> Result<Node, SQLError> {
    let has_aggregates = ranges.has_aggregates.get();
    let has_sublinks = has_sublinks || ranges.has_join_sublinks;
    let (rtable, permissions, fromlist) = ranges.into_nodes()?;
    let jointree = Node::new("FROMEXPR", [("fromlist", fromlist), ("quals", filter)]);
    Ok(Node::new(
        "QUERY",
        [
            ("commandType", native_discriminant(CmdType::CmdSelect)),
            (
                "querySource",
                native_discriminant(QuerySource::QsrcOriginal),
            ),
            ("canSetTag", true.into()),
            ("utilityStmt", Field::Null),
            ("resultRelation", 0.into()),
            ("hasAggs", has_aggregates.into()),
            ("hasWindowFuncs", false.into()),
            ("hasTargetSRFs", has_target_srfs.into()),
            ("hasSubLinks", has_sublinks.into()),
            ("hasDistinctOn", false.into()),
            ("hasRecursive", false.into()),
            ("hasModifyingCTE", false.into()),
            ("hasForUpdate", false.into()),
            ("hasRowSecurity", false.into()),
            ("hasGroupRTE", false.into()),
            ("isReturn", false.into()),
            ("cteList", Field::Null),
            ("rtable", rtable),
            ("rteperminfos", permissions),
            ("jointree", jointree.into()),
            ("mergeActionList", Field::Null),
            ("mergeTargetRelation", 0.into()),
            ("mergeJoinCondition", Field::Null),
            ("targetList", super::rows::node_list(targets)),
            (
                "override",
                native_discriminant(OverridingKind::OverridingNotSet),
            ),
            ("onConflict", Field::Null),
            ("returningOldAlias", Field::Null),
            ("returningNewAlias", Field::Null),
            ("returningList", Field::Null),
            ("groupClause", Field::Null),
            ("groupDistinct", false.into()),
            ("groupingSets", Field::Null),
            ("havingQual", Field::Null),
            ("windowClause", Field::Null),
            ("distinctClause", Field::Null),
            ("sortClause", Field::Null),
            ("limitOffset", Field::Null),
            ("limitCount", Field::Null),
            ("limitOption", native_discriminant(LimitOption::Default)),
            ("rowMarks", Field::Null),
            ("setOperations", Field::Null),
            ("constraintDeps", Field::Null),
            ("withCheckOptions", Field::Null),
            ("stmt_location", (-1).into()),
            ("stmt_len", (-1).into()),
        ],
    ))
}
