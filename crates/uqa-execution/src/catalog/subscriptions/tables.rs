//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve published tables in the subscriber database while holding their
//! relation locks. Publication names and filters stay on the publisher.

use super::{error, SubscriptionContext, SubscriptionPublisher, SubscriptionRegistry};
use crate::row_locks::RelationLockMode;
use std::num::NonZeroU32;
use uqa_core::{
    memory::{MemoryReservation, ProductionControl, ProductionMap, ProductionVec},
    RelationIdentity,
};
use uqa_sql::{
    catalog::{
        named_definitions::StoredDefinition,
        resolution::RelationKind,
        subscriptions::{StoredSubscription, SubscriptionRelation},
    },
    SQLError,
};

impl<R: SubscriptionRegistry> SubscriptionContext<'_, R> {
    fn bind_target(
        &self,
        relation: &RelationIdentity,
        control: &ProductionControl<'_>,
    ) -> Result<NonZeroU32, SQLError> {
        let name = relation.qualified_name_with_control(control)?;
        let (identity, _) = self.catalog.bind_ddl_source(
            self.locks,
            self.relations,
            &name,
            RelationLockMode::AccessShare,
            control,
            |identity, kind| {
                if kind != RelationKind::Table {
                    return Err(SQLError::Diagnostic {
                        sqlstate: "42809".into(),
                        message: format!(
                            "cannot use relation \"{}\" as logical replication target",
                            identity.qualified_name()
                        ),
                        detail: Some(
                            self.catalog
                                .bound_relation_catalog_kind(identity, kind)?
                                .unsupported_detail()
                                .into(),
                        ),
                        hint: None,
                    });
                }
                Ok(())
            },
        )?;
        let view = self.catalog.catalog_read_view();
        let table = view
            .snapshot()
            .tables
            .get(&identity)
            .ok_or_else(|| SQLError::UnknownTable(name.to_string()))?;
        NonZeroU32::new(table.catalog_oids.relation)
            .ok_or_else(|| SQLError::Internal("invalid subscription target OID".into()))
    }

    pub(super) fn synchronize_membership(
        &self,
        row: &mut StoredSubscription,
        copy_data: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Option<MemoryReservation>, SQLError> {
        let mut targets = ProductionMap::new(*control);
        let visit = &mut |identity: &RelationIdentity| {
            control.check()?;
            let oid = self.bind_target(identity, control)?;
            targets.insert_copy(oid, ())?;
            Ok(())
        };
        self.publisher(control)?.tables(row, visit, control)?;
        let mut next = ProductionVec::new(*control);
        next.reserve(targets.len())?;
        for (&oid, ()) in targets.iter() {
            control.check()?;
            let entry = row.relation_index(oid).map_or_else(
                || SubscriptionRelation::new(oid, copy_data),
                |i| row.relations[i],
            );
            next.push_copy(entry)?;
        }
        let (relations, lease) = next.finish()?.into_parts();
        row.relations = relations;
        Ok(lease)
    }

    pub(super) fn publisher(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<&dyn SubscriptionPublisher, SQLError> {
        control.check()?;
        self.publisher.as_deref().ok_or_else(|| {
            error(
                "08006",
                "could not connect to the publisher: no subscription publisher is configured",
            )
        })
    }
}

impl<R: SubscriptionRegistry> SubscriptionContext<'_, R> {
    /// Apply progress by OID. A worker for a removed subscription must not
    /// publish to a new subscription that happens to use its old name.
    pub fn advance_relation(
        &self,
        subscription: NonZeroU32,
        relation: NonZeroU32,
        progress: uqa_sql::catalog::subscriptions::TableSyncProgress,
    ) -> Result<bool, SQLError> {
        self.with_enabled(subscription, |name, row| {
            let index = row.relation_index(relation).ok_or_else(|| {
                error(
                    "42704",
                    format!("relation {relation} is not part of subscription \"{name}\""),
                )
            })?;
            let mut target = row.relations[index];
            if !target.advance(progress)? {
                return Ok(false);
            }
            self.writer.prepare_writer()?;
            let resources = self.catalog.session.catalog_row_resources()?;
            let (mut next, _lease) = row.copy_definition(&resources.control())?.into_parts();
            next.relations[index] = target;
            self.change(Some(name), Some((name, next)))?;
            Ok(true)
        })
    }

    /// DROP TABLE removes ready mappings with the target. In-progress copies
    /// survive only if the entire drop is rejected and rolled back.
    pub fn remove_table(&self, identity: &RelationIdentity) -> Result<(), SQLError> {
        use uqa_sql::catalog::subscriptions::SubscriptionRelationState;
        let registry = self.registry.subscriptions();
        if registry.is_empty() {
            return Ok(());
        }
        let view = self.catalog.catalog_read_view();
        let table = view
            .snapshot()
            .tables
            .get(identity)
            .ok_or_else(|| SQLError::UnknownTable(identity.qualified_name()))?;
        let oid = NonZeroU32::new(table.catalog_oids.relation)
            .ok_or_else(|| SQLError::Internal("invalid subscription target OID".into()))?;
        let resources = self.catalog.session.catalog_row_resources()?;
        let control = resources.control();
        for (name, original) in registry.iter() {
            control.check()?;
            if original.relation_index(oid).is_none() {
                continue;
            }
            self.lock(name, |row| {
                if row.oid != original.oid {
                    return Ok(());
                }
                let Some(index) = row.relation_index(oid) else {
                    return Ok(());
                };
                let state = row.relations[index].state();
                if state != SubscriptionRelationState::Ready {
                    return Err(SQLError::Diagnostic {
                        sqlstate: "22023".into(),
                        message: format!("could not drop relation mapping for subscription \"{name}\""),
                        detail: Some(format!(
                            "Table synchronization for relation \"{}\" is in progress and is in state \"{}\".",
                            identity.name, char::from(state.catalog_code())
                        )),
                        hint: Some(
                            "Use ALTER SUBSCRIPTION ... ENABLE to enable subscription if not already enabled or use DROP SUBSCRIPTION ... to drop the subscription.".into(),
                        ),
                    });
                }
                let (mut next, _lease) = row.copy_definition(&control)?.into_parts();
                next.relations.remove(index);
                self.change(Some(name), Some((name, next)))
            })?;
        }
        Ok(())
    }
}
