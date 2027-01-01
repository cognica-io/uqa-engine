//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Describe independently planned keys without executing the subquery or materializing candidates.

use super::{
    relation_scan, CTEScope, DirectTable, LocalInput, QueryBlockPlan, SQLError, SQLParam,
    SelectedAccess, SourceContext, SubqueryKeys,
};
use crate::catalog::projection::ScanExpressions;
use crate::query::{table_read::field_projection, table_sources::scan::subquery::Runtime};
use uqa_core::memory::{Produced, ProductionControl, ProductionString, ProductionVec};
use uqa_sql::{
    explain::ExplainSettings,
    plan::RelationalPlan,
    result::explain::{ScanAccess, ScanInitialization, ScanInitializer},
};

/// Only this part of a conjunction supplies an index key. Other terms
/// are evaluated after reading a candidate.
pub(super) enum ScanKey {
    Subquery(SubqueryKeys),
    Equality(Produced<String>),
}

impl ScanKey {
    fn matches(&self, term: &uqa_sql::ScalarExpr) -> bool {
        match self {
            Self::Subquery(key) => {
                SubqueryKeys::predicate(term).is_some_and(|(_, candidate)| candidate == *key)
            }
            Self::Equality(field) => {
                uqa_sql::catalog::index::lookup::EqualityDomain::input_equality(term).and_then(
                    |(column, _)| uqa_sql::semantics::mutation_inputs::top_level_column(column),
                ) == Some(field.as_str())
            }
        }
    }
}

pub(super) fn select<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    block: &QueryBlockPlan,
    local: &DirectTable<'_>,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    schema: &crate::RowSchema,
    control: &ProductionControl<'_>,
) -> Result<Option<SelectedAccess>, SQLError> {
    if !block.is_plain_projection() {
        return Ok(None);
    }
    let Some(source) = &block.from else {
        return Ok(None);
    };
    let Some(filters) = context.planning.qualifier_filters(block, source, ctes)? else {
        return Ok(None);
    };
    let Some(terms) = filters.get(local.qualifier) else {
        return Ok(None);
    };
    // Only independent, locally placed scalar predicates can supply these inputs.
    // A correlated subplan must keep the outer row it is evaluated against.
    if terms.len() < block.subqueries.len() {
        return Ok(None);
    }
    let mut placed = ProductionVec::new(*control);
    placed.reserve(block.subqueries.len())?;
    for _ in &block.subqueries {
        placed.push_copy(false)?;
    }
    let mut remaining = placed.len();
    for term in terms {
        control.check()?;
        if let Some((_, SubqueryKeys::Scalar(slot))) = SubqueryKeys::predicate(term) {
            let Some(seen) = placed.as_mut_slice().get_mut(slot) else {
                return Ok(None);
            };
            if !*seen {
                *seen = true;
                remaining -= 1;
            }
        }
    }
    if remaining != 0 {
        return Ok(None);
    }
    drop(placed);
    let Some(runtime) = Runtime::new(context, ctes, params, terms)? else {
        return Ok(None);
    };
    let catalog = ctes.catalog_read_view()?;
    let Some((column, keys @ SubqueryKeys::Scalar(_))) = runtime.resolve(
        local.definition,
        &local.canonical,
        &catalog,
        &|name, field| name == field,
        control,
    )?
    else {
        return Ok(None);
    };
    if filters.uses_sequential_scan(local.qualifier) {
        return Ok(Some(SelectedAccess::sequential()));
    }
    let (fields, _) = super::super::table::read_projection(
        context,
        block,
        local.bound(schema),
        ctes,
        local.definition,
        block.r#where.as_ref(),
    )?;
    let Some((index, index_only)) = field_projection(
        context.scans.tables,
        &local.canonical,
        local.definition,
        &column.name,
        &fields,
        ctes,
        control,
    )?
    else {
        return Ok(None);
    };
    Ok(Some(SelectedAccess {
        access: ScanAccess::Index {
            name: index.name,
            index_only,
            ordered: false,
            direction: crate::PhysicalScanDirection::default(),
        },
        ordered_distinct: false,
        key: Some(ScanKey::Subquery(keys)),
        index_columns: Some(index.columns),
    }))
}

pub(super) fn describe<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    block: &QueryBlockPlan,
    params: &[SQLParam],
    ctes: &mut CTEScope<S>,
    settings: &ExplainSettings,
    control: &ProductionControl<'_>,
) -> Result<Option<ScanInitialization>, SQLError> {
    let mut plans = ProductionVec::new(*control);
    for query in &block.subqueries {
        control.check()?;
        let RelationalPlan::QueryBlock(child) = &query.root else {
            return Ok(None);
        };
        if !query.ctes.is_empty() || !child.is_plain_projection() || !child.subqueries.is_empty() {
            return Ok(None);
        }
        let input = if child.is_result_projection() {
            let result_output = settings
                .verbose
                .then(|| {
                    ScanExpressions::result_output(
                        context.ctes.functions,
                        &ctes.catalog_read_view()?,
                        &ctes.relation_name_resolution()?,
                        child,
                        control,
                    )
                })
                .transpose()?;
            ScanInitializer {
                scan: None,
                result_output,
            }
        } else {
            let Some((scan, LocalInput::Direct)) =
                relation_scan(context, child, params, ctes, settings, true, control)?
            else {
                return Ok(None);
            };
            ScanInitializer {
                scan: Some(scan),
                result_output: None,
            }
        };
        plans.push_produced(control.finish(input, control.empty_reservation())?)?;
    }
    Ok(Some(ScanInitialization {
        plans: plans.finish()?,
        estimates: None,
    }))
}

type Conditions = (Option<Produced<String>>, Option<Produced<String>>);

pub(super) fn conditions(
    stmt: &QueryBlockPlan,
    expressions: &ScanExpressions<'_>,
    key: Option<&ScanKey>,
    control: &ProductionControl<'_>,
) -> Result<Conditions, SQLError> {
    let (Some(key), Some(predicate)) = (key, stmt.r#where.as_ref()) else {
        let condition = expressions
            .condition(stmt)?
            .as_deref()
            .map(|value| control.copy_text(value))
            .transpose()?;
        return Ok((condition, None));
    };
    let mut selected = None;
    let mut residual = ProductionString::new(*control);
    uqa_sql::semantics::visit_filter_parts_with_control(predicate, control, &mut |term| {
        let text = expressions.target(stmt, term)?;
        if selected.is_none() && key.matches(term) {
            selected = Some(control.copy_text(&text)?);
        } else {
            if !residual.is_empty() {
                residual.push_str(" AND ")?;
            }
            residual.push_str(&text)?;
        }
        Ok(())
    })?;
    Ok((
        selected,
        (!residual.is_empty())
            .then(|| residual.finish())
            .transpose()?,
    ))
}
