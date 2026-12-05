//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::{
    catalog::{view::StoredView, CatalogReadView},
    query::CTEScope,
};
use uqa_core::{
    memory::{ProductionControl, ProductionMap, ProductionSmallVec},
    RelationIdentity,
};
use uqa_sql::{
    binding::{
        production::ControlledBindingContext, view_dependencies::visit_row_security_relations,
    },
    catalog::{
        resolution::{RelationLookupMode, RelationNameResolution},
        roles::RoleReference,
        view::StoredViewKind,
    },
    plan::PlanRef,
    SQLError,
};

/// Check whether the original statement can run with row filtering disabled, including relations that later disappear through constant folding, projection pruning or CTE elimination.
pub fn require_unfiltered_input<S: Clone>(
    plan: PlanRef<'_>,
    scope: &CTEScope<S>,
    parent: Option<&ControlledBindingContext<'_>>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    let catalog = scope.catalog_read_view()?;
    let (mut resolution, _memory) = scope
        .relation_name_resolution_with_control(control)?
        .into_parts();
    let invoking = scope.invoking_role()?;
    let mut relations = PolicyRelations {
        catalog: &catalog,
        resolution: &mut resolution,
        views: ProductionSmallVec::new(*control),
        visited: ProductionMap::new(*control),
        control: *control,
    };
    relations.visit(plan, scope.privilege_subject()?, |name| {
        if scope.is_visible_cte(name) {
            return true;
        }
        parent.is_some_and(|parent| {
            RelationIdentity::borrowed_reference(name)
                .filter(|reference| reference.schema.is_none())
                .is_some_and(|reference| {
                    parent.ctes.get_name(reference.name).is_some()
                        || parent.deferred_ctes.get_name(reference.name).is_some()
                })
        })
    })?;
    while let Some(view) = relations.views.pop() {
        let subject = catalog.view_relation_subject(view, || Ok(invoking), control)?;
        relations.visit(PlanRef::Query(&view.query), &subject, |_| false)?;
    }
    Ok(())
}

struct PolicyRelations<'a, 'c> {
    catalog: &'a CatalogReadView,
    resolution: &'a mut RelationNameResolution,
    views: ProductionSmallVec<'c, [&'a StoredView; 4]>,
    visited: ProductionMap<'c, [u8; 16], ()>,
    control: ProductionControl<'c>,
}

impl PolicyRelations<'_, '_> {
    fn visit(
        &mut self,
        plan: PlanRef<'_>,
        inherited_subject: &RoleReference,
        is_inherited_cte: impl Fn(&str) -> bool,
    ) -> Result<(), SQLError> {
        visit_row_security_relations(plan, &self.control, &mut |name, authority| {
            if !authority.is_target && is_inherited_cte(name) {
                return Ok(());
            }
            self.resolution.set_lookup_mode(if authority.bound {
                RelationLookupMode::Bound
            } else {
                RelationLookupMode::Dynamic
            });
            if let Some((identity, table)) = self.catalog.table_entry_resolved_with_control(
                self.resolution,
                name,
                &self.control,
            )? {
                return self
                    .catalog
                    .table_row_security(
                        table,
                        authority.subject.unwrap_or(inherited_subject),
                        &self.control,
                    )?
                    .require_unfiltered(&identity.name);
            }
            if let Some(view) =
                self.catalog
                    .view_resolved_with_control(self.resolution, name, &self.control)?
            {
                if view.kind != StoredViewKind::Materialized
                    && self.visited.insert_copy(view.object_id, ())?.is_none()
                {
                    self.views.push(view)?;
                }
            }
            Ok(())
        })
    }
}
