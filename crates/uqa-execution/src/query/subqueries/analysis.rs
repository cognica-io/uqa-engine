//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Capture catalog and name resolution for SQL-owned correlation analysis.

use super::SubqueryServices;
use crate::query::CTEScope;
use uqa_sql::binding::correlation::{CorrelationContext, DecorrelatedExistsPlan};
use uqa_sql::{plan::QueryPlan, SQLError};

pub(super) fn decorrelate_exists<S: Clone + 'static>(
    services: &SubqueryServices<'_, S>,
    scope: &CTEScope<S>,
    plan: &QueryPlan,
) -> Result<Option<DecorrelatedExistsPlan>, SQLError> {
    let catalog = services.catalog.catalog_snapshot();
    let resolution = services.session.relation_name_resolution();
    uqa_sql::binding::correlation::decorrelate_exists_with_control(
        CorrelationContext {
            routines: services.routines,
            catalog: &catalog,
            resolution: &resolution,
            scoped_relations: Some(scope),
        },
        plan,
        &services.production_resources()?.control(),
    )
}

pub(super) fn query_depends_on_outer_row<S: Clone + 'static>(
    services: &SubqueryServices<'_, S>,
    scope: &CTEScope<S>,
    plan: &QueryPlan,
) -> Result<bool, SQLError> {
    let catalog = services.catalog.catalog_snapshot();
    let resolution = services.session.relation_name_resolution();
    uqa_sql::binding::correlation::query_depends_on_outer_row_with_control(
        CorrelationContext {
            routines: services.routines,
            catalog: &catalog,
            resolution: &resolution,
            scoped_relations: Some(scope),
        },
        plan,
        &services.production_resources()?.control(),
    )
}

impl<S: Clone> uqa_sql::binding::correlation::CorrelationRelations for CTEScope<S> {
    fn columns(&self, relation: &str) -> Option<&[String]> {
        self.materialized_reference(relation)
            .map(|rows| rows.row_schema().columns())
    }

    fn deferred_reference(&self, relation: &str) -> Option<&uqa_sql::plan::CTEPlan> {
        self.deferred_reference(relation)
    }
}
