//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A positive membership predicate with an independent, at-most-one-row
//! producer has the multiplicity of an inner join. Neither an empty input nor
//! a NULL equality can retain a row in WHERE. Keep other membership inputs
//! in their own namespace, including inputs that require deduplication.

use super::{
    MutableQueryPlan, MutableSourcePlan, OwnedScalarExpr, ProductionControl, QueryChildSlot,
    RelationalPlan, SQLError, ScalarExpr, SourcePlan,
};
use crate::SourceStatistics;
use uqa_sql::{
    ast::BinaryOp,
    catalog::index::lookup::SubqueryKeys,
    plan::{JoinExecutionStrategy, QueryBlockPlan, QueryPlan, QueryScalarSlot},
};

struct Range<'q> {
    block: &'q QueryBlockPlan,
    name: &'q str,
    qualifier: &'q str,
}

impl<'q> Range<'q> {
    fn projects_declared_fields(
        &self,
        statistics: &dyn SourceStatistics,
        work: &ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        for item in &self.block.projections {
            work.check()?;
            let Some(field) = self.field(&item.expr) else {
                return Ok(false);
            };
            if statistics.lookup_column(self.name, field).is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn direct(query: &'q QueryPlan) -> Option<Self> {
        let RelationalPlan::QueryBlock(block) = &query.root else {
            return None;
        };
        if !query.ctes.is_empty()
            || query.relation_privilege_subject.is_some()
            || !block.is_plain_projection()
            || block.has_projection_privileges()
        {
            return None;
        }
        let source @ SourcePlan::Table {
            name,
            column_aliases,
            executable_query: None,
            bound_columns: None,
            ..
        } = block.from.as_ref()?
        else {
            return None;
        };
        if !column_aliases.is_empty() {
            return None;
        }
        Some(Self {
            block,
            name,
            qualifier: source.visible_qualifier()?,
        })
    }

    fn field<'e>(&self, node: &'e ScalarExpr) -> Option<&'e str> {
        match node {
            ScalarExpr::Column(column) => Some(column),
            ScalarExpr::QualifiedColumn { qualifier, column } if qualifier == self.qualifier => {
                Some(column)
            }
            _ => None,
        }
    }

    fn singleton(
        &self,
        statistics: &dyn SourceStatistics,
        control: &ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        use uqa_sql::catalog::index::lookup::EqualityDomain;
        let Some((column, operand)) = self
            .block
            .r#where
            .as_ref()
            .and_then(EqualityDomain::input_equality)
        else {
            return Ok(false);
        };
        let Some(key) = self
            .field(column)
            .and_then(|name| statistics.lookup_column(self.name, name))
            .filter(|key| key.unique)
        else {
            return Ok(false);
        };
        key.domain.accepts_input(operand, &[], control)
    }
}

fn qualify(
    expression: OwnedScalarExpr,
    qualifier: &str,
    storage: &ProductionControl<'_>,
) -> Result<OwnedScalarExpr, SQLError> {
    expression.replace_nodes(storage, &mut |node| {
        let ScalarExpr::Column(name) = node else {
            return Ok(None);
        };
        Ok(Some(OwnedScalarExpr::positioned_column(
            storage.copy_text(name)?,
            Some(storage.copy_text(qualifier)?),
            name.position(),
            storage,
        )?))
    })
}

pub(in crate::optimizer) fn lift(
    query: MutableQueryPlan,
    statistics: &dyn SourceStatistics,
    work: &ProductionControl<'_>,
    storage: &ProductionControl<'_>,
) -> Result<MutableQueryPlan, SQLError> {
    let Some(outer) = Range::direct(&query) else {
        return Ok(query);
    };
    let Some(
        filter @ ScalarExpr::InSubquery {
            expr,
            negated: false,
            ..
        },
    ) = &outer.block.r#where
    else {
        return Ok(query);
    };
    let Some((_, SubqueryKeys::Membership(slot))) = SubqueryKeys::predicate(filter) else {
        return Ok(query);
    };
    let Some(input) = outer.block.subqueries.get(slot).and_then(Range::direct) else {
        return Ok(query);
    };
    let [target] = input.block.projections.as_slice() else {
        return Ok(query);
    };
    let (Some(left), Some(right)) = (input.field(&target.expr), outer.field(expr)) else {
        return Ok(query);
    };
    if outer.block.subqueries.len() != 1
        || !input.block.subqueries.is_empty()
        || input.qualifier == outer.qualifier
        || !input.singleton(statistics, work)?
        || crate::plan_cost::runtime_key(
            statistics,
            outer.block,
            outer.name,
            std::slice::from_ref(filter),
            work,
        )?
        .is_none()
    {
        return Ok(query);
    }
    if !outer.projects_declared_fields(statistics, work)? {
        return Ok(query);
    }
    let key = |field: &str, qualifier: &str, node: &ScalarExpr| {
        OwnedScalarExpr::positioned_column(
            storage.copy_text(field)?,
            Some(storage.copy_text(qualifier)?),
            node.reference_position(),
            storage,
        )
    };
    let equality = OwnedScalarExpr::binary(
        BinaryOp::Equal,
        key(right, outer.qualifier, expr)?,
        key(left, input.qualifier, &target.expr)?,
        storage,
    )?;
    let count = outer.block.projections.len();
    let owner = work.copy_text(outer.qualifier)?;
    let producer = work.copy_text(input.qualifier)?;
    let mut parts = None;
    let query = query.map_query_child(QueryChildSlot::Subquery(slot), storage, |child| {
        let (child, source) = child.take_source(storage)?;
        let (child, predicate) = child.take_where(storage)?;
        parts = source.zip(predicate);
        Ok(child)
    })?;
    let (source, predicate) =
        parts.ok_or_else(|| SQLError::Internal("missing membership input".into()))?;
    let (mut query, target) = query.take_source(storage)?;
    let target = target.ok_or_else(|| SQLError::Internal("missing membership target".into()))?;
    let source =
        MutableSourcePlan::cross_join(source, target, false, storage)?.split_join(storage)?;
    let joined = source.shell.assemble(
        source.left,
        source.right,
        Some(equality),
        JoinExecutionStrategy::Auto,
        storage,
    )?;
    for slot in 0..count {
        work.check()?;
        query = query.map_scalar(QueryScalarSlot::Projection(slot), storage, |expr| {
            qualify(expr, &owner, storage)
        })?;
    }
    let query = query
        .replace_where(Some(qualify(predicate, &producer, storage)?), storage)?
        .replace_source(Some(joined), storage)?
        .discard_source_analysis(storage)?
        .prune_subqueries_with_workspace(storage, work)?;
    let RelationalPlan::QueryBlock(block) = &query.root else {
        unreachable!()
    };
    let access = super::super::choose_access_path(block);
    query.set_access(access, storage)
}
