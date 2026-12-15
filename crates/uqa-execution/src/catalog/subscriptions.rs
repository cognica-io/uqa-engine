//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Manage remote publication lists and a subscription's local replication origin.

pub mod persistence {
    crate::catalog::named_tuples::stored_rows!(
        subscriptions,
        Subscriptions,
        StoredSubscription,
        SubscriptionCatalogInput,
        Subscription,
        "uqa.subscription.v1:"
    );
}

mod changes;
mod tables;
mod worker;
pub use changes::{PublisherOperation, SubscriptionPublisher, SubscriptionTables};

use super::{
    context::CatalogContext,
    named_tuples::{self, NamedRow},
    notices::CatalogNotices,
    replication_origins::{OriginChange, OriginRegistry},
    security::roles::locking::RoleLockContext,
};
use crate::{row_locks::RelationLockMode, schema::namespaces::SchemaStatementWriter};
use uqa_core::{catalog_role::PredefinedRole, memory::ProductionControl};
use uqa_sql::{
    ast::{SubscriptionAction as Action, SubscriptionStmt},
    catalog::{
        named_definitions::StoredDefinition,
        roles::{identity::RoleBinding, require_set_role, resolve_role_specification},
        security::{
            database::DatabaseACLPrivilege, database_inquiry::DatabasePrivilegeInquiry,
            ownership::require_relation_ownership,
        },
        subscriptions::{StoredSubscription, Subscriptions},
    },
    routines::security::RoutineExecutionAuthority,
    SQLError, SQLNotice,
};

pub trait SubscriptionTransactions {
    fn remove_subscription_table(
        &self,
        relation: &uqa_core::RelationIdentity,
    ) -> Result<(), SQLError>;
    fn reassign_subscription(&self, oid: u32, owner: &RoleBinding) -> Result<(), SQLError>;
    fn execute_subscription(
        &self,
        statement: &SubscriptionStmt,
        in_block: bool,
    ) -> Result<(), SQLError>;
}

pub trait SubscriptionRegistry:
    OriginRegistry
    + super::comments::CommentPublication
    + super::security_labels::SecurityLabelPublication
{
    fn subscriptions(&self) -> Subscriptions;
    fn publish_subscriptions(&self, registry: Subscriptions);
}

pub struct SubscriptionContext<'a, R> {
    pub catalog: CatalogContext<'a>,
    pub database: DatabasePrivilegeInquiry<'a>,
    pub roles: RoleLockContext<'a>,
    pub authority: &'a dyn RoutineExecutionAuthority,
    pub registry: &'a R,
    pub locks: &'a dyn crate::row_locks::binding::RelationLockSession,
    pub relations: &'a dyn crate::row_locks::binding::RelationLockCatalog,
    pub publisher: Option<std::sync::Arc<dyn SubscriptionPublisher>>,
    pub writer: &'a dyn SchemaStatementWriter,
    pub notices: &'a dyn CatalogNotices,
}

fn error(code: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: code.into(),
        message: message.into(),
    }
}

fn missing(name: &str) -> SQLError {
    error("42704", format!("subscription \"{name}\" does not exist"))
}

fn permission(message: &str, detail: impl Into<String>) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "42501".into(),
        message: message.into(),
        detail: Some(detail.into()),
        hint: None,
    }
}

fn outside_block(command: &str, in_block: bool) -> Result<(), SQLError> {
    if in_block {
        return Err(error(
            "25001",
            format!("{command} cannot run inside a transaction block"),
        ));
    }
    Ok(())
}

impl<R: SubscriptionRegistry> SubscriptionContext<'_, R> {
    fn require_owner(&self, name: &str, row: &StoredSubscription) -> Result<(), SQLError> {
        require_relation_ownership(
            name,
            StoredSubscription::CLASS.label(),
            self.authority
                .current_user_has_role_identity_privileges(row.owner),
        )
    }

    fn reserve_name(&self, name: &str) -> Result<(), SQLError> {
        named_tuples::lock_name::<StoredSubscription>(self.roles.session, name)?;
        if self.registry.subscriptions().contains_key(name) {
            return Err(error(
                "42710",
                format!("subscription \"{name}\" already exists"),
            ));
        }
        Ok(())
    }

    fn change(
        &self,
        previous: Option<&str>,
        replacement: Option<(&str, StoredSubscription)>,
    ) -> Result<(), SQLError> {
        let current = self.registry.subscriptions();
        let oid = replacement.as_ref().map(|(_, row)| row.oid).or_else(|| {
            previous
                .and_then(|name| current.get(name))
                .map(|row| row.oid)
        });
        let next = named_tuples::changed(
            current,
            self.registry.named_tuple_storage(),
            previous,
            replacement,
        )?;
        self.registry.publish_subscriptions(next);
        if let (Some(oid), Some(stats)) = (oid, self.catalog.session.statistics()) {
            stats.subscription_changed(oid.get());
        }
        Ok(())
    }

    fn lock<T>(
        &self,
        name: &str,
        read: impl FnOnce(&StoredSubscription) -> Result<T, SQLError>,
    ) -> Result<Option<T>, SQLError> {
        named_tuples::with_locked(
            self.roles.session,
            name,
            || self.registry.subscriptions(),
            missing,
            read,
        )
    }

    fn with_enabled<T>(
        &self,
        subscription: std::num::NonZeroU32,
        operation: impl FnOnce(&str, &StoredSubscription) -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        let missing = || {
            error(
                "42704",
                format!("subscription with OID {subscription} does not exist"),
            )
        };
        let registry = self.registry.subscriptions();
        let (name, _) = registry.by_oid(subscription.get()).ok_or_else(missing)?;
        self.lock(name, |row| {
            if row.oid != subscription {
                return Err(missing());
            }
            self.require_owner(name, row)?;
            if !row.enabled {
                return Err(error(
                    "55000",
                    format!("subscription \"{name}\" is disabled"),
                ));
            }
            operation(name, row)
        })?
        .ok_or_else(missing)
    }

    fn change_owner(
        &self,
        name: &str,
        row: &StoredSubscription,
        owner: &RoleBinding,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        if row.owner == owner.identity() {
            return Ok(());
        }
        self.require_owner(name, row)?;
        self.require_password_privilege(row.password_required)?;
        self.roles.lock(owner, RelationLockMode::AccessShare)?;
        if !self.authority.current_user_is_superuser() {
            require_set_role(
                &self.roles.roles.role_definitions(),
                &self.roles.roles.role_memberships(),
                &self.database.names.current_role(),
                &owner.name,
            )?;
            self.database.ensure_database_privilege(
                &self.database.names.current_role(),
                DatabaseACLPrivilege::Create,
            )?;
        }
        let (mut updated, _lease) = row.copy_definition(control)?.into_parts();
        updated.owner = owner.identity();
        self.change(Some(name), Some((name, updated)))
    }

    pub fn reassign_owner(&self, oid: u32, owner: &RoleBinding) -> Result<(), SQLError> {
        let current = self.registry.subscriptions();
        let Some((name, _)) = current.by_oid(oid) else {
            return Ok(());
        };
        let resources = self.catalog.session.catalog_row_resources()?;
        self.lock(name, |row| {
            if row.oid.get() != oid {
                return Err(missing(name));
            }
            self.change_owner(name, row, owner, &resources.control())
        })?
        .ok_or_else(|| missing(name))
    }

    fn create_owner(&self, control: &ProductionControl<'_>) -> Result<RoleBinding, SQLError> {
        let role = PredefinedRole::CREATE_SUBSCRIPTION;
        if !self
            .authority
            .current_user_has_role_identity_privileges_with_control(role.identity, control)?
        {
            return Err(permission(
                "permission denied to create subscription",
                format!(
                    "Only roles with privileges of the \"{}\" role may create subscriptions.",
                    role.name
                ),
            ));
        }
        let active = self.database.names.current_role();
        let owner = self.roles.bind(&active)?;
        self.roles.lock(&owner, RelationLockMode::AccessShare)?;
        self.database
            .ensure_database_privilege(&active, DatabaseACLPrivilege::Create)?;
        Ok(owner)
    }

    fn drop_subscription(
        &self,
        name: &str,
        if_exists: bool,
        in_block: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let found = self.lock(name, |row| {
            self.require_owner(name, row)?;
            if row.slot_name.is_some() {
                outside_block("DROP SUBSCRIPTION", in_block)?;
            }
            let address = uqa_sql::catalog::dependencies::ObjectAddress::whole(
                StoredSubscription::CLASS.class_id(),
                row.oid.get(),
            );
            super::security_labels::remove_objects(
                self.registry,
                self.roles.session,
                std::iter::once(address),
            )?;
            super::comments::remove(self.registry, [address])?;
            self.change(Some(name), None)?;
            OriginChange::Drop.subscription(self.registry, row.oid, control)?;
            if let Some(slot) = &row.slot_name {
                self.publisher(control)?
                    .apply(row, PublisherOperation::Drop, control)?;
                self.notices.notice(SQLNotice::notice(format!(
                    "dropped replication slot \"{slot}\" on publisher"
                )));
            }
            Ok(())
        })?;
        if found.is_none() {
            if !if_exists {
                return Err(missing(name));
            }
            self.notices
                .notice(SQLNotice::notice(format!("{}, skipping", missing(name))));
        }
        Ok(())
    }

    fn alter_subscription(
        &self,
        name: &str,
        action: Action,
        in_block: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        self.lock(name, |original| {
            self.require_owner(name, original)?;
            let (mut row, _lease) = original.copy_definition(control)?.into_parts();
            if let Action::Rename(to) = action {
                self.database.ensure_database_privilege(
                    &self.database.names.current_role(),
                    DatabaseACLPrivilege::Create,
                )?;
                self.reserve_name(&to)?;
                return self.change(Some(name), Some((&to, row)));
            }
            let change = self.alter(name, &mut row, action, in_block, control)?;
            let _targets = if let changes::Alteration::Refresh { copy_data } = change {
                self.synchronize_membership(&mut row, copy_data, control)?
            } else {
                None
            };
            self.change(Some(name), Some((name, row)))?;
            if let changes::Alteration::Publisher(operation) = change {
                self.publisher(control)?
                    .apply(original, operation, control)?;
            }
            Ok(())
        })?
        .ok_or_else(|| missing(name))
    }

    pub fn execute(&self, statement: &SubscriptionStmt, in_block: bool) -> Result<(), SQLError> {
        self.writer.prepare_writer()?;
        let resources = self.catalog.session.catalog_row_resources()?;
        let control = resources.control();
        let (SubscriptionStmt { name, action }, _lease) =
            statement.clone_with_control(&control)?.into_parts();
        match action {
            Action::Create {
                connection,
                publications,
                connect,
                enabled,
                create_slot,
                copy_data,
                options,
            } => {
                if create_slot {
                    outside_block(
                        "CREATE SUBSCRIPTION ... WITH (create_slot = true)",
                        in_block,
                    )?;
                }
                let owner = self.create_owner(&control)?;
                self.reserve_name(&name)?;
                let oid = named_tuples::allocate(
                    &self.catalog,
                    self.roles.session,
                    StoredSubscription::CLASS,
                )?;
                let mut row = StoredSubscription::new(
                    oid,
                    owner.identity(),
                    &name,
                    connection,
                    publications,
                    enabled,
                    &options,
                );
                self.require_password_privilege(row.password_required)?;
                self.check_connection(&row, &control)?;
                StoredSubscription::validate_publications(&row.publications, &control)?;
                let _targets = if connect {
                    self.synchronize_membership(&mut row, copy_data, &control)?
                } else {
                    None
                };
                self.change(None, Some((&name, row)))?;
                OriginChange::Create.subscription(self.registry, oid, &control)?;
                if create_slot {
                    let subscriptions = self.registry.subscriptions();
                    let row = subscriptions.get(&name).ok_or_else(|| missing(&name))?;
                    self.publisher(&control)?
                        .apply(row, PublisherOperation::Create, &control)?;
                    if let Some(slot) = &row.slot_name {
                        self.notices.notice(SQLNotice::notice(format!(
                            "created replication slot \"{slot}\" on publisher"
                        )));
                    }
                } else if !connect {
                    self.notices.notice(SQLNotice::warning("subscription was created, but is not connected")
                        .with_hint("To initiate replication, you must manually create the replication slot, enable the subscription, and refresh the subscription."));
                }
                Ok(())
            }
            Action::Owner(owner) => {
                let owner = self
                    .roles
                    .bind(&resolve_role_specification(self.database.names, &owner))?;
                self.lock(&name, |row| self.change_owner(&name, row, &owner, &control))?
                    .ok_or_else(|| missing(&name))
            }
            Action::Drop { if_exists, .. } => {
                self.drop_subscription(&name, if_exists, in_block, &control)
            }
            action => self.alter_subscription(&name, action, in_block, &control),
        }
    }
}
