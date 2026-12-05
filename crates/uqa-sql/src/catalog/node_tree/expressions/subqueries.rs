//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Encode SELECT targets at their own query level, retaining each correlated attribute's physical origin.

use super::super::select::{native_discriminant, SubLinkType};
use super::{
    common_context_expression_type, ColumnType, Encoder, Field, Node, SQLError, TypedNode,
};
use crate::ast::{Projection, SelectStmt};
use crate::plan::{ExpressionPlan, ProjectionPlan, QueryPlan, RelationalPlan};
use crate::type_resolution::CallInputTypes;
use crate::ScalarExpr;
use pg_query::protobuf::{CmdType, LimitOption, OverridingKind, QuerySource};
use uqa_core::memory::ProductionControl;

impl Encoder<'_> {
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
            if let ScalarExpr::ScalarSubquery(index) = node {
                let query = subqueries.get(*index).ok_or_else(|| {
                    super::super::invalid("scalar subquery is outside its owning query")
                })?;
                let RelationalPlan::QueryBlock(block) = &query.root else {
                    return Err(SQLError::Unsupported("catalog subquery result type".into()));
                };
                let [target] = block.projections.as_slice() else {
                    return Err(scalar_width_error());
                };
                let ty = self
                    .scalar_type(&target.expr, &block.subqueries)?
                    .unwrap_or(ColumnType::Text);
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
        kind: SubLinkType,
        query: &SelectStmt,
    ) -> Result<TypedNode, SQLError> {
        if query.from.is_some()
            || !query.values.is_empty()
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
        if kind == SubLinkType::Scalar && query.projections.len() != 1 {
            return Err(scalar_width_error());
        }
        let child = Self {
            context: self.context,
            levels_up: self.levels_up + 1,
            has_sublinks: std::cell::Cell::new(false),
            has_set_calls: std::cell::Cell::new(false),
        };
        let mut targets = Vec::with_capacity(query.projections.len());
        let mut result_type = ColumnType::Boolean;
        for (index, projection) in query.projections.iter().enumerate() {
            let (target, ty) = child.target(projection, index)?;
            targets.push(target.into());
            if kind == SubLinkType::Scalar {
                result_type = ty;
            }
        }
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
        let select = select_node(targets, filter, child.has_sublinks.get(), has_target_srfs);
        self.has_sublinks.set(true);
        Ok(TypedNode {
            node: Node::new(
                "SUBLINK",
                [
                    ("subLinkType", native_discriminant(kind.native())),
                    ("subLinkId", 0.into()),
                    ("testexpr", Field::Null),
                    ("operName", Field::Null),
                    ("subselect", select.into()),
                    ("location", (-1).into()),
                ],
            ),
            ty: Some(result_type),
        })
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
            value = Self::coerce(value, &ColumnType::Text, 2)?;
        }
        super::collations::assign(&mut value.node)?;
        let ty = value.type_ref()?.clone();
        let (relation, attribute) = if value.node.kind == "VAR" {
            let attribute = value.node.integer("varattno")?;
            let relation = match (&ty, attribute) {
                (ColumnType::Composite(row), 0) => Some(row.relation_oid),
                _ => self.context.schema.attribute_relation_oid(attribute),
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

fn scalar_width_error() -> SQLError {
    SQLError::Parse("subquery must return only one column".into())
}

fn select_node(
    targets: Vec<Field>,
    filter: Field,
    has_sublinks: bool,
    has_target_srfs: bool,
) -> Node {
    let jointree = Node::new("FROMEXPR", [("fromlist", Field::Null), ("quals", filter)]);
    Node::new(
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
            ("hasAggs", false.into()),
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
            ("rtable", Field::Null),
            ("rteperminfos", Field::Null),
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
    )
}
