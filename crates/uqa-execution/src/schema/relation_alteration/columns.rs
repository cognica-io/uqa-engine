//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Renaming a table, foreign table or view attribute preserves the relation and
//! row type. Publish dependent definitions in the same write transaction.

use uqa_core::RelationIdentity;
use uqa_sql::{catalog::relation_oids::RelationCatalogOids, SQLError};

pub struct ColumnRenameContext<'a> {
    pub views: crate::schema::view_references::ViewReferenceContext<'a>,
    pub routines: crate::routines::rewrites::RoutineRewriteContext<'a>,
    pub events: crate::schema::events::context::EventLifecycleContext<'a>,
    pub values: crate::schema::composites::values::CompositeValueContext<'a>,
    pub publications: crate::catalog::publications::PublicationContext<'a>,
    pub statistics: crate::catalog::statistics::StatisticsContext<'a>,
    pub changes: &'a dyn crate::schema::publication::dependencies::CatalogPublicationChanges,
    pub tuples: &'a dyn crate::catalog::identity::tuple_heap::RelationTupleAllocator,
}

impl ColumnRenameContext<'_> {
    pub(super) fn rewrite_expressions(
        &self,
        oid: u32,
        rewrite: impl Fn(&mut uqa_sql::ast::Expr) -> Result<(), String>,
    ) -> Result<(), SQLError> {
        self.statistics.rewrite_keys(oid, &rewrite)?;
        self.publications.rewrite_filters(oid, rewrite)
    }

    pub(crate) fn rename(
        &self,
        relation: &RelationIdentity,
        oids: RelationCatalogOids,
        from: &str,
        to: &str,
        publish: impl FnOnce(&str, uqa_core::TupleLocation) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let row_type = oids
            .row_type
            .ok_or_else(|| SQLError::Internal("relation has no row type identity".into()))?;
        let rebuild = crate::schema::composites::values::rewrite_composite_values(
            &self.values,
            row_type,
            &uqa_sql::expr::composites::AttributeChange::Rename {
                from: from.to_owned(),
                to: to.to_owned(),
            },
        )?;
        let location = self
            .tuples
            .allocate_relation_tuple(
                crate::catalog::identity::tuple_heap::RelationTupleKind::Attribute,
            )
            .map_err(|error| {
                crate::storage_errors::storage_error("rename relation attribute", &error)
            })?;
        let canonical = relation.qualified_name();
        self.rewrite_definitions(&canonical, oids.relation, from, to)?;
        publish(&canonical, location)?;
        self.rewrite_routines_and_events(relation, &canonical, from, to)?;
        self.changes.catalog_registry_changed();
        self.changes.prepared_relation_changed(relation);
        crate::schema::composites::values::rebuild_indexes(&self.values, rebuild)
    }

    /// Bind dependent definitions against the original attribute in this write transaction.
    pub fn rewrite_definitions(
        &self,
        canonical: &str,
        relation_oid: u32,
        from: &str,
        to: &str,
    ) -> Result<(), SQLError> {
        crate::schema::view_references::rewrite_view_column_references(
            &self.views,
            canonical,
            from,
            to,
        )
        .map_err(|error| {
            uqa_sql::catalog::errors::storage_error("rename dependent view column", &error)
        })?;
        self.rewrite_expressions(relation_oid, |expr| {
            uqa_sql::schema::dependencies::rewrites::rename_schema_expr_column(expr, from, to)
        })
    }

    /// Routine and event rewrites use the new published row descriptor.
    pub fn rewrite_routines_and_events(
        &self,
        relation: &RelationIdentity,
        canonical: &str,
        from: &str,
        to: &str,
    ) -> Result<(), SQLError> {
        crate::routines::rewrites::rewrite_routine_column_references(
            &self.routines,
            relation,
            from,
            to,
        )?;
        self.events
            .rename_event_column_inner(canonical, from, to)
            .map_err(|error| uqa_sql::catalog::errors::storage_error("rename event column", &error))
    }
}
