//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//
//! Recursive physical operator assembly for FROM sources.

/// Build a complete FROM source as a pull-based physical operator. Unlike the compatibility `build_join_rows_*` entry points below, this is the query executor's primary path and never collects a join, view, CTE, derived table, or table-function result into a cardinality-sized `Vec`.
use super::{
    attach_qualifier_filter, build_function_group_source_operator, build_function_source_operator,
    build_join_source_operator, build_subquery_source_operator, build_table_source_operator,
    build_values_source_operator, CTEScope, ColumnPrune, QualifierFilters, SQLError, SQLParam,
    SourceContext, SourcePlan,
};
use crate::query::binding::sources::SourceBindings;

pub fn build_join_operator_with_ctes<'a, S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'a, S>,
    from: &SourcePlan,
    params: &'a [SQLParam],
    ctes: &mut CTEScope<S>,
    prune: Option<&ColumnPrune>,
    filters: Option<&QualifierFilters>,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    build_join_operator_with_ctes_at_path(
        context,
        from,
        params,
        ctes,
        prune,
        filters,
        SourcePath::Plain,
        None,
    )
}

/// Rechecks retain the pin path. During EXPLAIN ANALYZE the block instead
/// owns the correspondence between SQL inputs and measured source slots.
#[derive(Default)]
pub(super) enum SourcePath<'s> {
    #[default]
    Plain,
    Recheck(Vec<u8>),
    Explained {
        slot: usize,
        children: &'s [crate::query::measurement::JoinSlot],
    },
    Probe(usize),
    Ordered {
        column: u16,
        slot: Option<usize>,
        observation: Option<&'s crate::query::measurement::ScanObservation>,
    },
}
impl SourcePath<'_> {
    pub(super) fn child(&self, right: bool) -> Result<Self, SQLError> {
        Ok(match self {
            Self::Plain => Self::Plain,
            Self::Recheck(path) => {
                let mut child = path.clone();
                child.push(u8::from(right));
                Self::Recheck(child)
            }
            Self::Explained { slot, children } => {
                let next = children
                    .get(*slot)
                    .ok_or_else(|| SQLError::Internal("missing explained join slot".into()))?;
                Self::Explained {
                    slot: next.children[usize::from(right)],
                    children,
                }
            }
            Self::Probe(_) | Self::Ordered { .. } => {
                return Err(SQLError::Internal(
                    "index access expected a base relation".into(),
                ))
            }
        })
    }
    pub(super) fn observation(&self) -> Option<&crate::query::measurement::ScanObservation> {
        match self {
            Self::Explained { slot, children } => children.get(*slot)?.observation.as_ref(),
            Self::Ordered { observation, .. } => *observation,
            _ => None,
        }
    }
    pub(super) fn recheck(&self) -> Option<&[u8]> {
        match self {
            Self::Recheck(path) => Some(path),
            _ => None,
        }
    }
    pub(super) fn slot(&self) -> Option<usize> {
        match self {
            Self::Explained { slot, .. } | Self::Probe(slot) => Some(*slot),
            Self::Ordered { slot, .. } => *slot,
            _ => None,
        }
    }
}

pub fn build_join_operator_with_recheck_pins<'a, S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'a, S>,
    from: &SourcePlan,
    params: &'a [SQLParam],
    ctes: &mut CTEScope<S>,
    prune: Option<&ColumnPrune>,
    filters: Option<&QualifierFilters>,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    build_join_operator_with_ctes_at_path(
        context,
        from,
        params,
        ctes,
        prune,
        filters,
        SourcePath::Recheck(Vec::new()),
        None,
    )
}

/// Recursively assemble a source tree while tracking tuple-recheck paths.
#[expect(
    clippy::too_many_arguments,
    reason = "keeps source metadata and tuple recheck paths scoped to physical assembly"
)]
pub(super) fn build_join_operator_with_ctes_at_path<'a, S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'a, S>,
    from: &SourcePlan,
    params: &'a [SQLParam],
    ctes: &mut CTEScope<S>,
    prune: Option<&ColumnPrune>,
    filters: Option<&QualifierFilters>,
    path: SourcePath<'_>,
    bindings: Option<&SourceBindings<'_>>,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    let slot = path.slot();
    let input = (|| {
        use crate::PhysicalOperator;
        let bindings = bindings.filter(|binding| binding.matches_source(from));

        if context.planning.source_is_empty(from) {
            return empty_source_operator(context, from, params, ctes, None);
        }

        if let Some(source) = path
            .recheck()
            .and_then(|path| ctes.recheck_source_row(path))
        {
            let scan: Box<dyn PhysicalOperator + 'a> = Box::new(
                crate::TableScan::from_physical_rows(source.schema, vec![source.row]),
            );
            if matches!(
                from,
                SourcePlan::Values { .. } | SourcePlan::RetainedRows(_)
            ) || filters
                .and_then(|filters| filters.get(&source.qualifier))
                .is_some_and(|parts| parts.iter().any(uqa_sql::semantics::contains_retrieval))
            {
                return Ok(scan);
            }
            return attach_qualifier_filter(
                scan,
                &source.qualifier,
                filters,
                context,
                params,
                ctes,
            );
        }

        match from {
            SourcePlan::RetainedRows(source) => Ok(Box::new(
                super::retained_source::build_retained_source_operator(source)?,
            )),
            SourcePlan::Table { .. } => {
                build_table_source_operator(context, from, params, ctes, prune, filters, &path)
            }
            SourcePlan::Join { .. } => build_join_source_operator(
                context, from, params, ctes, prune, filters, path, bindings,
            ),
            SourcePlan::Values { .. } => {
                build_values_source_operator(context, from, params, ctes, prune, filters)
            }
            SourcePlan::Function { .. } => {
                build_function_source_operator(context, from, params, ctes, prune, filters)
            }
            SourcePlan::FunctionGroup { .. } => {
                build_function_group_source_operator(context, from, params, ctes, prune, filters)
            }
            SourcePlan::Subquery { .. } => build_subquery_source_operator(
                context, from, params, ctes, prune, filters, bindings,
            ),
        }
    })()?;
    let kind = match from {
        SourcePlan::Table {
            executable_query: Some(_),
            ..
        } => "Named Query Scan",
        SourcePlan::Table { .. } => crate::query::diagnostics::RELATION_SCAN,
        SourcePlan::Join { .. } => "Join Source",
        SourcePlan::Subquery { .. } => "Subquery Scan",
        SourcePlan::Values { .. } => "Values Scan",
        SourcePlan::RetainedRows(_) => "Retained Rows Scan",
        SourcePlan::Function { .. } => "Function Scan",
        SourcePlan::FunctionGroup { .. } => "Function Group Scan",
    };
    context
        .scans
        .runtime
        .diagnostics
        .observe_source(input, kind, slot)
}

/// Keep the analyzed row descriptor while omitting every removed scan's initialization and row effects. SELECT authorization is performed by the containing block before assembly.
pub(crate) fn empty_source_operator<'a, S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'a, S>,
    source: &SourcePlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    outer: Option<&crate::RowSchema>,
) -> Result<Box<dyn crate::PhysicalOperator + 'a>, SQLError> {
    let outer = outer.or_else(|| ctes.row_lock_outer_row().map(|row| &row.schema));
    let schema = super::bind_source_plan_schema(
        context.ctes.routines,
        source,
        params,
        ctes,
        outer,
        &context.ctes.production_resources()?.control(),
    )?;
    if schema.columns_are_open(None) {
        return Err(SQLError::Routine {
            sqlstate: "42P18".into(),
            message: "cannot determine runtime table-function columns from an empty input".into(),
        });
    }
    Ok(Box::new(crate::TableScan::from_physical_rows(
        schema,
        Vec::new(),
    )))
}
