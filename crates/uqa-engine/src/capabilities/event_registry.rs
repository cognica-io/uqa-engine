//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retained event registries and pending constraint-event state for native lifecycle execution.
use crate::Engine;
use uqa_core::RelationIdentity;
use uqa_execution::row_locks::{shared_objects::SharedCatalogLock, RelationLockMode};
use uqa_execution::schema::events::context::{ConstraintTriggerEvents, EventLifecycleContext};
use uqa_sql::{ast::CommandTag, catalog::events::DatabaseEvent, SQLError};
use uqa_sql::{
    ast::TableHierarchy,
    catalog::{
        constraints::ConstraintIdentity,
        events::{
            definition::lookup::{EventLookupContext, EventPartitionCatalog},
            reads::{EventCatalogReads, EventLookupState, RuleCatalogRead, TriggerCatalogRead},
            RuleCatalog, TriggerCatalog,
        },
    },
};

impl Engine {
    pub(crate) fn event_lookup_context(&self) -> EventLookupContext<'_> {
        EventLookupContext {
            analysis: self.event_analysis_context(),
            partitions: self,
            registry: self,
            state: self,
        }
    }
    pub(crate) fn event_lifecycle_context(&self) -> EventLifecycleContext<'_> {
        EventLifecycleContext {
            identities: self.catalog_identity_reservation_context(),
            lookup: self.event_lookup_context(),
            catalog: self.event_catalog_context(),
            writer: self,
            notices: &self.runtime.notices,
            views: self,
            constraint_names: self.schema_publication_context().constraint_names(),
            pending: self,
        }
    }
}
fn login_event_database_lock() -> SharedCatalogLock<'static> {
    SharedCatalogLock::Object {
        class_id: uqa_sql::catalog::dependencies::DATABASE_CLASS,
        oid: uqa_sql::catalog::databases::CURRENT.oid,
    }
}

impl uqa_execution::catalog::event_triggers::EventTriggerPublication for Engine {
    fn enable_database_login_events(&self) -> Result<(), SQLError> {
        use uqa_execution::row_locks::shared_objects::SharedObjectLockSession;
        let lock = self.acquire_shared_catalog(
            login_event_database_lock(),
            RelationLockMode::AccessExclusive,
        )?;
        uqa_execution::catalog::security::database_lifecycle::set_login_event_flag(
            &self.database_privilege_context(),
            true,
        )?;
        lock.retain();
        Ok(())
    }

    fn event_triggers(&self) -> uqa_sql::catalog::events::EventTriggers {
        self.durable.event_triggers.read().clone()
    }

    fn event_trigger_storage(&self) -> Option<uqa_storage::PersistentStorageSession> {
        Some(uqa_storage::PersistentStorageSession::new(
            self.storage.catalog.clone()?,
            self.storage.backend.clone()?,
        ))
    }

    fn publish_event_triggers(&self, definitions: uqa_sql::catalog::events::EventTriggers) {
        *self.durable.event_triggers.write() = definitions;
        self.note_catalog_registry_changed();
    }
}

impl uqa_execution::catalog::event_triggers::EventTriggerTransactions for Engine {
    fn fire_event_triggers(
        &self,
        event: uqa_sql::catalog::events::DatabaseEvent,
        tag: uqa_sql::ast::CommandTag,
    ) -> Result<(), uqa_sql::SQLError> {
        if self.durable.event_triggers.read().is_empty() || !self.event_triggers_enabled() {
            return Ok(());
        }
        self.invoke_database_event_handlers(event, tag).map(|_| ())
    }

    fn change_event_trigger(
        &self,
        statement: &uqa_sql::ast::EventTriggerStmt,
    ) -> Result<(), uqa_sql::SQLError> {
        self.with_implicit_definition_transaction(|engine| {
            engine.database_event_trigger_context().execute(statement)
        })
    }
}

impl Engine {
    fn event_triggers_enabled(&self) -> bool {
        uqa_sql::semantics::parameters::value::parse_bool(
            &self
                .session
                .setting(uqa_sql::semantics::parameters::catalog::EVENT_TRIGGERS_SETTING),
        )
        .expect("validated boolean event_triggers setting")
    }

    fn invoke_database_event_handlers(
        &self,
        event: DatabaseEvent,
        tag: CommandTag,
    ) -> Result<bool, SQLError> {
        uqa_execution::catalog::event_triggers::fire(
            &self.catalog_execution(),
            &self.routine_invocation_context(),
            event,
            tag,
            self.session_replication_role_is_replica(),
        )
    }

    pub(crate) fn run_login_event(&self) -> Result<(), SQLError> {
        if !self.event_triggers_enabled()
            || !self
                .catalog_execution()
                .catalog_read_view()
                .has_login_event_triggers()
        {
            return Ok(());
        }
        self.transaction(|engine| {
            let _snapshot = engine.prepare_explicit_statement_snapshot(true)?;
            if engine.invoke_database_event_handlers(DatabaseEvent::Login, CommandTag::Login)?
                || engine.durable.event_triggers.read().has_enabled_login()
            {
                return Ok(());
            }
            let Some(lock) = engine.acquire_catalog_lock(
                login_event_database_lock(),
                RelationLockMode::AccessExclusive,
                false,
            )?
            else {
                return Ok(());
            };
            if !engine
                .try_prepare_storage_maintenance_writer()
                .map_err(|error| {
                    uqa_execution::storage_errors::storage_error(
                        "retire database login event flag",
                        &error,
                    )
                })?
            {
                return Ok(());
            }
            if !engine.durable.event_triggers.read().has_enabled_login() {
                uqa_execution::catalog::security::database_lifecycle::set_login_event_flag(
                    &engine.database_privilege_context(),
                    false,
                )?;
                lock.retain();
            }
            Ok(())
        })
    }

    pub(crate) fn database_event_trigger_context(
        &self,
    ) -> uqa_execution::catalog::event_triggers::EventTriggerContext<'_> {
        uqa_execution::catalog::event_triggers::EventTriggerContext {
            catalog: self.catalog_execution(),
            writer: self,
            roles: uqa_execution::catalog::security::roles::locking::RoleLockContext {
                roles: self,
                session: self,
            },
            role_names: self,
            routine_names: self,
            authority: self,
            deletion: self,
            publication: self,
            notices: &self.runtime.notices,
        }
    }
}

impl EventCatalogReads for Engine {
    fn read_rules(&self) -> RuleCatalogRead<'_> {
        Box::new(self.durable.rules.read())
    }
    fn read_triggers(&self) -> TriggerCatalogRead<'_> {
        Box::new(self.durable.triggers.read())
    }
}
impl EventPartitionCatalog for Engine {
    fn contains_loaded_table(&self, relation: &RelationIdentity) -> bool {
        self.storage.tables.read().contains_key(relation)
    }
    fn table_names(&self) -> Result<Vec<String>, String> {
        Engine::table_names_in_execution(self).map_err(|error| error.to_string())
    }
    fn try_table_hierarchy(&self, name: &str) -> Result<TableHierarchy, String> {
        Engine::try_table_hierarchy(self, name).map_err(|error| error.to_string())
    }
}
impl ConstraintTriggerEvents for Engine {
    fn forget(&self, identity: &ConstraintIdentity) {
        self.forget_constraint_trigger_events(identity);
    }
    fn rename_trigger(&self, identity: &ConstraintIdentity, name: &str) {
        self.rename_pending_constraint_trigger(identity, name);
    }
    fn rename_constraint(&self, identity: &ConstraintIdentity, name: &str) {
        self.rename_constraint_trigger_identity(identity, name);
    }
}

impl Engine {
    pub(crate) fn event_catalog_context(
        &self,
    ) -> uqa_execution::schema::events::EventCatalogContext<'_> {
        uqa_execution::schema::events::EventCatalogContext {
            registry: self,
            publication: self,
            changes: self,
        }
    }
}
impl uqa_execution::schema::events::EventCatalogGuards for Engine {
    fn triggers(&self) -> uqa_execution::schema::events::TriggerCatalogWrite<'_> {
        Box::new(self.durable.triggers.write())
    }
    fn rules(&self) -> uqa_execution::schema::events::RuleCatalogWrite<'_> {
        Box::new(self.durable.rules.write())
    }
}
impl uqa_execution::schema::events::EventCatalogPublication for Engine {
    fn finish_publication(&self) -> Result<(), uqa_sql::SQLError> {
        self.publish_catalog_constraint_tuples()
    }
    fn persist_triggers(
        &self,
        triggers: &uqa_sql::catalog::events::TriggerCatalog,
    ) -> Result<(), uqa_sql::SQLError> {
        uqa_execution::schema::events::persistence::persist_trigger_catalog_snapshot(
            self.storage.catalog.as_deref(),
            self,
            triggers,
        )
    }
    fn persist_rules(
        &self,
        rules: &uqa_sql::catalog::events::RuleCatalog,
    ) -> Result<(), uqa_sql::SQLError> {
        uqa_execution::schema::events::persistence::persist_rule_catalog_snapshot(
            self.storage.catalog.as_deref(),
            self,
            rules,
        )
    }
}

impl EventLookupState for Engine {
    fn query_rules(&self) -> Option<&RuleCatalog> {
        self.query_catalog_snapshot
            .as_ref()
            .map(|snapshot| snapshot.rules.as_ref())
    }
    fn query_triggers(&self) -> Option<&TriggerCatalog> {
        self.query_catalog_snapshot
            .as_ref()
            .map(|snapshot| snapshot.triggers.as_ref())
    }
    fn session_replication_role_is_replica(&self) -> bool {
        Engine::session_replication_role_is_replica(self)
    }
}

impl Engine {
    pub(crate) fn event_restore_context(
        &self,
    ) -> uqa_execution::schema::events::persistence::EventRestoreContext<'_> {
        uqa_execution::schema::events::persistence::EventRestoreContext {
            analysis: self.event_analysis_context(),
            reads: self,
            catalog: self.event_catalog_context(),
            relations: self,
        }
    }
}
use uqa_sql::{ast::RelationPersistence, catalog::events::persistence::EventRelationPersistence};
impl EventRelationPersistence for Engine {
    fn rule_relation_is_temporary(&self, relation: &RelationIdentity) -> bool {
        self.storage
            .tables
            .read()
            .get(relation)
            .is_some_and(|table| table.persistence == RelationPersistence::Temporary)
            || self
                .durable
                .views
                .read()
                .get(relation)
                .is_some_and(|view| view.persistence == RelationPersistence::Temporary)
            || self
                .durable
                .foreign_catalog
                .tables()
                .get(relation)
                .is_some_and(|table| table.persistence == RelationPersistence::Temporary)
    }
    fn trigger_relation_persistence(
        &self,
        relation: &RelationIdentity,
    ) -> Option<RelationPersistence> {
        self.storage
            .tables
            .read()
            .get(relation)
            .map(|table| table.persistence)
            .or_else(|| {
                self.durable
                    .views
                    .read()
                    .get(relation)
                    .map(|view| view.persistence)
            })
            .or_else(|| {
                self.durable
                    .foreign_catalog
                    .tables()
                    .get(relation)
                    .map(|table| table.persistence)
            })
    }
}
