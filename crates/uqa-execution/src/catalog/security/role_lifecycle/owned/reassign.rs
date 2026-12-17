//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transfer catalog objects selected by their shared ownership dependencies in one transaction.

use super::{roles::SourceRoles, OwnershipAction};
use crate::{
    catalog::{
        collations::CollationContext,
        projection::{CatalogDependencies, CatalogObject, RelationKind},
        security::{
            database_lifecycle::{self, DatabasePrivilegeContext},
            role_lifecycle::context::RoleExecutionContext,
            table_ownership::TableOwnershipContext,
        },
        text_search::TextSearchContext,
    },
    routines::privileges::{self, RoutinePrivilegeContext},
    schema::{
        deletion::{catalog_dependencies, CatalogChangeLocks, CatalogRemovalContext},
        foreign_creation::ForeignCreationContext,
        foreign_table_alteration::{self, ForeignTableAlterContext},
        namespaces::{self, SchemaOwnerContext},
        relation_alteration::RelationOwnerAction,
        sequences::role_ownership::{self, SequenceRoleOwnershipContext},
        types::{self, TypeLifecycleContext},
        view_alteration::{self, ViewAlterContext},
    },
};
use std::collections::BTreeSet;
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::ReassignOwnedStmt,
    catalog::{
        dependencies::{
            ObjectAddress, SharedDependencyKind, DATABASE_CLASS, DEFAULT_ACL_CLASS, ROLE_CLASS,
            USER_MAPPING_CLASS,
        },
        roles::{
            identity::RoleBinding, require_set_role, resolve_role_specification, role_inherits,
        },
        DATABASE_OID,
    },
    SQLError,
};

pub trait ReassignOwnedTransaction {
    fn reassign_owned(&self, statement: &ReassignOwnedStmt) -> Result<(), SQLError>;
}

pub struct ReassignOwnedContext<'a> {
    pub roles: RoleExecutionContext<'a>,
    pub objects: CatalogRemovalContext<'a>,
    pub tables: TableOwnershipContext<'a>,
    pub views: ViewAlterContext<'a>,
    pub foreign_tables: ForeignTableAlterContext<'a>,
    pub sequences: SequenceRoleOwnershipContext<'a>,
    pub schemas: SchemaOwnerContext<'a>,
    pub routines: RoutinePrivilegeContext<'a>,
    pub types: TypeLifecycleContext<'a>,
    pub statistics: crate::catalog::statistics::StatisticsContext<'a>,
    pub publications: crate::catalog::publications::PublicationContext<'a>,
    pub subscriptions: &'a dyn crate::catalog::subscriptions::SubscriptionTransactions,
    pub collations: CollationContext<'a>,
    pub text_search: TextSearchContext<'a>,
    pub event_triggers: crate::catalog::event_triggers::EventTriggerContext<'a>,
    pub foreign: ForeignCreationContext<'a>,
    pub database: DatabasePrivilegeContext<'a>,
}

impl ReassignOwnedContext<'_> {
    pub fn execute(&self, statement: &ReassignOwnedStmt) -> Result<(), SQLError> {
        let sources = SourceRoles::resolve(&self.roles, &statement.roles)?;
        let catalog = self.roles.analysis.roles;
        let names = self.roles.analysis.names;
        let recipient = resolve_role_specification(names, &statement.new_owner)
            .bind(&catalog.role_definitions());
        // PostgreSQL checks privileges of every source role before reporting an unknown or inaccessible recipient.
        sources.lock(
            &self.roles,
            OwnershipAction::Reassign,
            recipient.as_ref().ok(),
        )?;
        let recipient = recipient?;
        {
            let definitions = catalog.role_definitions();
            let name = recipient.require_name(&definitions)?;
            if !role_inherits(
                &definitions,
                &catalog.role_memberships(),
                &names.current_role(),
                &recipient,
            ) {
                return Err(SQLError::Diagnostic {
                    sqlstate: "42501".into(),
                    message: "permission denied to reassign objects".into(),
                    detail: Some(format!(
                        "Only roles with privileges of role \"{name}\" may reassign objects to it."
                    )),
                    hint: None,
                });
            }
        }
        let mut locks = CatalogChangeLocks::default();
        for source in sources.ordered() {
            OwnershipAction::Reassign.reject_pinned(source, &self.roles)?;
            self.transfer(source, &recipient, &mut locks)?;
        }
        Ok(())
    }

    fn transfer(
        &self,
        source: &RoleBinding,
        recipient: &RoleBinding,
        locks: &mut CatalogChangeLocks,
    ) -> Result<(), SQLError> {
        loop {
            let catalog = catalog_dependencies(&self.objects.catalog)?;
            let targets = ownership_dependencies(&catalog, source);
            if targets.is_empty() {
                return Ok(());
            }
            if locks.lock_objects(&self.objects, targets.iter().copied())? {
                continue;
            }
            let relations = targets
                .iter()
                .filter_map(|&address| match catalog.catalog_object(address) {
                    Some(CatalogObject::Relation { identity, .. }) => Some(identity),
                    _ => None,
                })
                .collect::<BTreeSet<_>>();
            if locks.prepare_write(&self.objects, relations)? {
                continue;
            }
            for target in targets {
                self.change_owner(&catalog, target, source, recipient)?;
            }
            return Ok(());
        }
    }

    fn change_owner(
        &self,
        catalog: &CatalogDependencies,
        address: ObjectAddress,
        source: &RoleBinding,
        recipient: &RoleBinding,
    ) -> Result<(), SQLError> {
        let oid = address.object_id;
        // Shared ownership was read from the locked catalog generation. Each publisher operates on the selected incarnation.
        let missing = || SQLError::Internal(format!("missing owned catalog object {address:?}"));
        match catalog.catalog_object(address) {
            Some(CatalogObject::Relation { identity, kind, .. }) => {
                self.change_relation(&identity, kind, recipient)
            }
            Some(CatalogObject::Type(oid)) => {
                types::reassign_type_owner(&self.types, oid, recipient.identity())
            }
            Some(CatalogObject::EventTrigger { name, oid }) => {
                self.event_triggers.reassign_owner(&name, oid, recipient)
            }
            Some(CatalogObject::Schema(name)) => {
                namespaces::change_schema_owner(&self.schemas, &name, recipient)
            }
            Some(CatalogObject::Routine { object_id }) => {
                let view = self.objects.catalog.catalog.current_catalog_snapshot();
                let definition = view
                    .sql_function_by_oid(oid)?
                    .filter(|routine| routine.def.object_id == Some(object_id))
                    .ok_or_else(missing)?;
                privileges::change_routine_owner(
                    &self.routines,
                    definition,
                    &definition.def.name,
                    recipient,
                )
            }
            Some(CatalogObject::ForeignServer { name, object_id }) => {
                let server = self
                    .foreign
                    .registry
                    .servers()
                    .get(&name)
                    .filter(|s| s.metadata.object_id == object_id)
                    .cloned()
                    .ok_or_else(missing)?;
                self.foreign.reassign_server_owner(server, recipient)
            }
            Some(CatalogObject::ForeignWrapper { name, object_id }) => {
                let wrapper = self
                    .foreign
                    .registry
                    .wrappers()
                    .get(&name)
                    .filter(|w| w.identity.object_id == object_id)
                    .cloned()
                    .ok_or_else(missing)?;
                self.foreign.reassign_wrapper_owner(wrapper, recipient)
            }
            Some(CatalogObject::TextSearch(address)) => self
                .text_search
                .reassign_configuration(address.object_id, recipient),
            Some(CatalogObject::ModelInstance(oid)) => {
                crate::catalog::extensions::instances::reassign(
                    self.objects.extensions,
                    oid,
                    recipient.identity(),
                )
            }
            Some(CatalogObject::Extension(oid)) => crate::catalog::extensions::reassign(
                self.objects.extensions,
                oid,
                recipient.identity(),
            ),
            Some(CatalogObject::Publication { oid, member: None }) => {
                self.publications.reassign_owner(oid, recipient)
            }
            Some(CatalogObject::Statistics(oid)) => self.statistics.reassign_owner(oid, recipient),
            Some(CatalogObject::IndexSupport(address)) => crate::catalog::index_support::reassign(
                &self.objects.catalog,
                &self.types.creation,
                self.objects.type_support,
                address,
                recipient,
            ),
            Some(CatalogObject::Operator(oid)) => crate::catalog::operators::reassign(
                &self.objects.catalog,
                &self.types.creation,
                self.objects.type_support,
                oid,
                recipient,
            ),
            Some(CatalogObject::Collation(oid)) => self.collations.reassign_owner(oid, recipient),
            Some(CatalogObject::LargeObject(oid)) => {
                self.change_large_object_owner(oid, source, recipient)
            }
            None if address.class_id == uqa_sql::catalog::dependencies::SUBSCRIPTION_CLASS => {
                self.subscriptions.reassign_subscription(oid, recipient)
            }
            None if address.class_id == DATABASE_CLASS && i64::from(oid) == DATABASE_OID => {
                self.require_transfer_role(source, recipient)?;
                database_lifecycle::reassign_owner(&self.database, recipient.identity())
            }
            other => Err(SQLError::Internal(format!(
                "unhandled object ownership dependency {address:?} ({other:?})"
            ))),
        }
    }

    fn change_large_object_owner(
        &self,
        oid: u32,
        source: &RoleBinding,
        recipient: &RoleBinding,
    ) -> Result<(), SQLError> {
        self.require_transfer_role(source, recipient)?;
        self.objects
            .large_objects
            .reassign_owner(oid, recipient.identity())
    }

    fn change_relation(
        &self,
        identity: &RelationIdentity,
        kind: RelationKind,
        recipient: &RoleBinding,
    ) -> Result<(), SQLError> {
        let action = RelationOwnerAction::ReassignOwned;
        match kind {
            RelationKind::Table => self.tables.change_owner(identity, recipient, action),
            RelationKind::Sequence => role_ownership::change_sequence_owner(
                &self.sequences,
                &identity.qualified_name(),
                identity,
                recipient,
                action,
            ),
            RelationKind::View | RelationKind::MaterializedView => {
                view_alteration::change_view_owner(
                    &self.views,
                    identity,
                    &identity.qualified_name(),
                    kind,
                    recipient,
                    action,
                )
            }
            RelationKind::ForeignTable => foreign_table_alteration::change_foreign_table_owner(
                &self.foreign_tables,
                identity,
                recipient,
                action,
            ),
            RelationKind::Index | RelationKind::CompositeType => Err(SQLError::Internal(format!(
                "dependent {kind:?} has an independent owner dependency"
            ))),
        }
    }

    fn require_transfer_role(
        &self,
        source: &RoleBinding,
        recipient: &RoleBinding,
    ) -> Result<(), SQLError> {
        if source.identity() == recipient.identity() {
            return Ok(());
        }
        let catalog = self.roles.analysis.roles;
        let definitions = catalog.role_definitions();
        require_set_role(
            &definitions,
            &catalog.role_memberships(),
            &self.roles.analysis.names.current_role(),
            recipient.require_name(&definitions)?,
        )
    }
}

fn ownership_dependencies(catalog: &CatalogDependencies, role: &RoleBinding) -> Vec<ObjectAddress> {
    let owner = ObjectAddress::whole(ROLE_CLASS, role.oid);
    let mut targets = catalog
        .shared()
        .iter()
        .filter(|edge| {
            edge.referenced == owner
                && edge.kind == SharedDependencyKind::Owner
                && (edge.database == 0 || i64::from(edge.database) == DATABASE_OID)
                && !matches!(
                    edge.dependent.class_id,
                    DEFAULT_ACL_CLASS | USER_MAPPING_CLASS
                )
        })
        .map(|edge| edge.dependent)
        .collect::<Vec<_>>();
    // A new object's namespace and foreign wrapper exist before the objects that use them.
    targets.sort_by_key(|target| (target.object_id, target.class_id));
    targets
}
