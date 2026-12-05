//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Place the table's security barrier below user predicates and column aliases. Policies always see the base descriptor, including columns omitted from the query.

use super::super::{
    attach_qualifier_filter, ColumnPrune, CteScope, PhysicalOperator, QualifierFilters,
    SourceContext, SourcePlan,
};
use crate::{
    catalog::{CatalogReadView, CatalogTableSnapshot, RelationNameResolution},
    physical::construction::OperatorBuild,
    query::{
        row_security,
        source_projection::bound_source_operator,
        table_sources::scan::{local_scan, ScanColumns},
    },
    ColumnSelection, Filter,
};
use std::sync::Arc;
use uqa_core::{memory::ProductionControl, RelationIdentity};
use uqa_sql::{
    catalog::row_security::{RowSecurityMode, RowSecurityStatus},
    plan::MutableSourcePlan,
    SQLError, SQLParam,
};

pub(super) struct ProtectedTable<'s> {
    catalog: &'s CatalogReadView,
    table: &'s CatalogTableSnapshot,
    relation: &'s RelationIdentity,
}

impl<'s> ProtectedTable<'s> {
    pub(super) fn resolve<S: Clone>(
        catalog: &'s CatalogReadView,
        resolution: &RelationNameResolution,
        name: &str,
        scope: &CteScope<S>,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>, SQLError> {
        let Some((relation, table)) =
            catalog.table_entry_resolved_with_control(resolution, name, control)?
        else {
            return Ok(None);
        };
        if !table.row_security.enabled {
            return Ok(None);
        }
        let status = catalog.table_row_security(table, scope.privilege_subject()?, control)?;
        if scope.row_security == RowSecurityMode::RequireUnfiltered {
            status.require_unfiltered(&relation.name)?;
        }
        match status {
            RowSecurityStatus::Enforced { .. } => Ok(Some(Self {
                catalog,
                table,
                relation,
            })),
            RowSecurityStatus::Disabled | RowSecurityStatus::Bypassed => Ok(None),
        }
    }

    pub(super) fn scan<'a, S: Clone + Send + Sync + 'static>(
        &self,
        context: &SourceContext<'a, S>,
        source: &SourcePlan,
        params: &'a [SQLParam],
        scope: &CteScope<S>,
        prune: Option<&ColumnPrune>,
        filters: Option<&QualifierFilters>,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        let SourcePlan::Table {
            qualifier,
            alias,
            column_aliases,
            bound_columns,
            include_descendants,
            ..
        } = source
        else {
            unreachable!("a protected table has a bound table source");
        };
        let qualifier = alias.as_deref().unwrap_or(qualifier);
        let requested = prune.and_then(|columns| columns.get(qualifier));
        let resources = context.ctes.production_resources()?;
        let control = resources.control();
        let name = self.relation.qualified_name_with_control(&control)?;
        let raw = MutableSourcePlan::table(
            &name,
            &self.relation.name,
            None,
            *include_descendants,
            &control,
        )?;
        let (scan, _) = local_scan(
            context.scans,
            &raw,
            scope,
            ScanColumns::PolicyRow {
                requested,
                lock_qualifier: qualifier,
            },
            None,
            &[],
            None,
            &control,
        )?
        .ok_or_else(|| SQLError::UnknownTable(name.as_str().into()))?;
        let (scan, policies) = OperatorBuild::run(scan, |scan| {
            row_security::ReadPolicies::prepare(
                context,
                self.table,
                self.catalog,
                scope,
                scan.row_schema(),
                scope.source_row_lock(qualifier, &name, false).is_some(),
            )
        })?;
        let filtered = Filter::with_row_predicate(scan, Arc::new(policies)).into_boxed(&control)?;
        let filtered = bound_source_operator(filtered, bound_columns.as_deref())?;
        let output = ColumnSelection::with_scan_projection_with_control(
            filtered,
            qualifier,
            column_aliases,
            requested,
            scope.lock_identities.emit,
            &control,
        )?;
        attach_qualifier_filter(output, qualifier, filters, context, params, scope)
    }
}
