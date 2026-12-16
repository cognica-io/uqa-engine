//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Supply native schema contexts at each statement and transaction boundary.

use crate::{session::StatementReadSnapshot, Engine};
use uqa_execution::statement::context::schemas::{
    SchemaOwnerTransactions, SchemaOwnerWrite, SchemaStatementInputs,
};
use uqa_sql::{SQLError, SQLResult};
impl SchemaStatementInputs<StatementReadSnapshot> for Engine {
    fn index_creation_context(
        &self,
    ) -> uqa_execution::schema::indexes::creation::IndexCreationContext<'_> {
        Engine::index_creation_context(self)
    }
    fn table_alter_entry_context(
        &self,
    ) -> uqa_execution::schema::table_alteration::entry::TableAlterEntryContext<
        '_,
        StatementReadSnapshot,
    > {
        Engine::table_alter_entry_context(self)
    }
    fn domain_creation_context(&self) -> uqa_execution::schema::domains::DomainCreationContext<'_> {
        Engine::domain_creation_context(self)
    }
    fn domain_alter_context(
        &self,
    ) -> uqa_execution::schema::domains::alteration::DomainAlterContext<'_, StatementReadSnapshot>
    {
        Engine::domain_alter_context(self)
    }
    fn composite_type_context(
        &self,
    ) -> uqa_execution::schema::composites::CompositeTypeContext<'_> {
        Engine::composite_type_context(self)
    }
    fn type_declaration_context(&self) -> uqa_execution::schema::types::TypeDeclarationContext<'_> {
        uqa_execution::schema::types::TypeDeclarationContext {
            types: self.type_lifecycle_context(),
            catalog: self.catalog_execution(),
            shells: self.shell_completion_context(),
            routines: self.routine_registration_context(),
            allocate_identity: || {
                crate::new_nonzero_catalog_identity("type", "object identity")
                    .map_err(|error| SQLError::Internal(error.to_string()))
            },
        }
    }
    fn enum_type_context(&self) -> uqa_execution::schema::enums::EnumTypeContext<'_> {
        Engine::enum_type_context(self)
    }
    fn shell_type_context(&self) -> uqa_execution::schema::shell_types::ShellTypeContext<'_> {
        Engine::shell_type_context(self)
    }
    fn type_lifecycle_context(&self) -> uqa_execution::schema::types::TypeLifecycleContext<'_> {
        Engine::type_lifecycle_context(self)
    }
    fn schema_creation_context(
        &self,
    ) -> uqa_execution::schema::namespaces::SchemaCreationContext<'_> {
        Engine::schema_creation_context(self)
    }
    fn schema_privilege_context(
        &self,
    ) -> uqa_execution::schema::namespaces::privileges::SchemaPrivilegeContext<'_> {
        Engine::schema_privilege_context(self)
    }
    fn database_privilege_context(
        &self,
    ) -> uqa_execution::catalog::security::database_lifecycle::DatabasePrivilegeContext<'_> {
        Engine::database_privilege_context(self)
    }
    fn sequence_privilege_context(
        &self,
    ) -> uqa_execution::catalog::security::sequence_lifecycle::SequencePrivilegeContext<'_> {
        Engine::sequence_privilege_context(self)
    }
    fn vacuum_execution_context(&self) -> uqa_execution::maintenance::VacuumContext<'_> {
        Engine::vacuum_execution_context(self)
    }
    fn table_lock_context(&self) -> uqa_execution::statement::table_locks::TableLockContext<'_> {
        Engine::table_lock_context(self)
    }
    fn truncate_context(&self) -> uqa_execution::schema::truncate::TruncateContext<'_> {
        Engine::truncate_context(self)
    }
}
impl SchemaOwnerTransactions for Engine {
    fn with_owner_write(&self, operation: SchemaOwnerWrite<'_>) -> Result<SQLResult, SQLError> {
        self.with_implicit_transaction(|engine| operation(&engine.schema_owner_context()))
    }
}

impl uqa_execution::catalog::type_support::TypeSupportPublication for Engine {
    fn index_support(&self) -> uqa_sql::catalog::index::operator_families::declared::IndexSupport {
        self.durable.index_support.read().clone()
    }
    fn publish_index_support(
        &self,
        next: uqa_sql::catalog::index::operator_families::declared::IndexSupport,
    ) {
        *self.durable.index_support.write() = next;
        self.note_catalog_registry_changed();
    }
    fn operators(&self) -> uqa_sql::catalog::operators::declared::Operators {
        self.durable.operators.read().clone()
    }
    fn publish_operators(&self, next: uqa_sql::catalog::operators::declared::Operators) {
        *self.durable.operators.write() = next;
        self.note_catalog_registry_changed();
    }
    fn casts(&self) -> uqa_sql::catalog::casts::Casts {
        self.durable.casts.read().clone()
    }
    fn publish_casts(&self, next: uqa_sql::catalog::casts::Casts) {
        *self.durable.casts.write() = next;
        self.note_catalog_registry_changed();
    }
    fn transforms(&self) -> uqa_sql::catalog::transforms::Transforms {
        self.durable.transforms.read().clone()
    }
    fn support_catalog(&self) -> Option<&dyn uqa_storage::CatalogFacade> {
        self.storage.catalog.as_deref()
    }
    fn publish_transforms(&self, next: uqa_sql::catalog::transforms::Transforms) {
        *self.durable.transforms.write() = next;
        self.note_catalog_registry_changed();
    }
}

impl uqa_execution::catalog::type_support::TypeSupportTransactions for Engine {
    fn with_type_support_write(
        &self,
        write: uqa_execution::catalog::type_support::TypeSupportWrite<'_>,
    ) -> Result<(), SQLError> {
        self.with_implicit_definition_transaction(|engine| {
            write(&uqa_execution::catalog::type_support::TypeSupportContext {
                types: engine.type_lifecycle_context(),
                catalog: engine.catalog_execution(),
                routine_types: engine,
                routine_names: engine,
                publication: engine,
                deletion: engine,
            })
        })
    }
}

impl uqa_execution::catalog::text_search::TextSearchPublication for Engine {
    fn text_search_definitions(
        &self,
    ) -> uqa_sql::catalog::text_search::definitions::TextSearchDefinitions {
        self.durable.text_search_definitions.read().clone()
    }
    fn text_search_catalog(&self) -> Option<&dyn uqa_storage::CatalogFacade> {
        self.storage.catalog.as_deref()
    }
    fn publish_text_search_definitions(
        &self,
        next: uqa_sql::catalog::text_search::definitions::TextSearchDefinitions,
    ) {
        *self.durable.text_search_definitions.write() = next;
        self.note_catalog_registry_changed();
    }
}

impl Engine {
    pub(crate) fn text_search_context(
        &self,
    ) -> uqa_execution::catalog::text_search::TextSearchContext<'_> {
        uqa_execution::catalog::text_search::TextSearchContext {
            catalog: self.catalog_execution(),
            creation: self.relation_creation_context(),
            writer: self,
            publication: self,
            deletion: self,
            notices: self,
            cancellation: &self.runtime.cancellation,
        }
    }
}

impl uqa_execution::catalog::text_search::TextSearchTransactions for Engine {
    fn execute_text_search(&self, stmt: &uqa_sql::ast::TextSearchStmt) -> Result<(), SQLError> {
        self.with_definition_publication(|engine| engine.text_search_context().execute(stmt))
    }
}

impl uqa_execution::catalog::collations::CollationPublication for Engine {
    fn collation_definitions(
        &self,
    ) -> uqa_sql::catalog::collations::registry::CollationDefinitions {
        self.durable.collation_definitions.read().clone()
    }
    fn collation_catalog(&self) -> Option<&dyn uqa_storage::CatalogFacade> {
        self.storage.catalog.as_deref()
    }
    fn publish_collation_definitions(
        &self,
        next: uqa_sql::catalog::collations::registry::CollationDefinitions,
    ) {
        *self.durable.collation_definitions.write() = next;
        self.note_catalog_registry_changed();
    }
}

impl Engine {
    pub(crate) fn collation_context(
        &self,
    ) -> uqa_execution::catalog::collations::CollationContext<'_> {
        uqa_execution::catalog::collations::CollationContext {
            catalog: self.catalog_execution(),
            creation: self.relation_creation_context(),
            writer: self,
            publication: self,
            deletion: self,
            notices: self,
            cancellation: &self.runtime.cancellation,
        }
    }
}

impl uqa_execution::catalog::collations::CollationTransactions for Engine {
    fn execute_collation(&self, stmt: &uqa_sql::ast::CollationStmt) -> Result<(), SQLError> {
        self.with_definition_publication(|engine| engine.collation_context().execute(stmt))
    }
}

impl uqa_execution::catalog::statistics::StatisticsPublication for Engine {
    fn statistics_objects(&self) -> uqa_sql::catalog::statistics::StatisticsObjects {
        self.durable.statistics_objects.read().clone()
    }

    fn statistics_storage(&self) -> Option<uqa_storage::PersistentStorageSession> {
        self.persistent_catalog_session()
    }

    fn publish_statistics_objects(
        &self,
        definitions: uqa_sql::catalog::statistics::StatisticsObjects,
    ) {
        *self.durable.statistics_objects.write() = definitions;
        self.note_catalog_registry_changed();
    }
}

impl Engine {
    pub(crate) fn statistics_context(
        &self,
    ) -> uqa_execution::catalog::statistics::StatisticsContext<'_> {
        uqa_execution::catalog::statistics::StatisticsContext {
            authority: self.table_privilege_context(),
            creation: self.relation_creation_context(),
            schema: self,
            bindings: self,
            relations: self,
            locks: self,
            writer: self,
            publication: self,
            deletion: self,
            notices: self,
            cancellation: &self.runtime.cancellation,
        }
    }
}

impl uqa_execution::catalog::statistics::StatisticsTransactions for Engine {
    fn execute_statistics(&self, statement: &uqa_sql::ast::StatisticsStmt) -> Result<(), SQLError> {
        self.with_definition_publication(|engine| engine.statistics_context().execute(statement))
    }
}

use uqa_execution::catalog::{
    extensions::{ExtensionContext, ExtensionPublication, ExtensionTransactions},
    object_annotation::{AnnotationCommand, ObjectAnnotationContext},
    security::roles::locking::RoleLockContext,
};
use uqa_sql::{
    ast::ExtensionStmt,
    catalog::extensions::{
        InitialPrivileges, InstalledExtensions, ModelInstances, ModelStatistics,
    },
};

impl ExtensionPublication for Engine {
    fn script_state(&self) -> &uqa_execution::catalog::extensions::ScriptState {
        &self.session.extension_script
    }

    fn installed_extensions(&self) -> InstalledExtensions {
        self.durable.installed_extensions.read().clone()
    }

    fn initial_privileges(&self) -> InitialPrivileges {
        self.durable.initial_privileges.read().clone()
    }
    fn publish_initial_privileges(&self, rows: InitialPrivileges) {
        *self.durable.initial_privileges.write() = rows;
        self.note_catalog_registry_changed();
    }

    fn model_instances(&self) -> ModelInstances {
        self.durable.model_instances.read().clone()
    }
    fn publish_model_instances(&self, rows: ModelInstances) {
        *self.durable.model_instances.write() = rows;
        self.note_catalog_registry_changed();
    }

    fn model_statistics(&self) -> ModelStatistics {
        self.durable.model_statistics.read().clone()
    }
    fn publish_model_statistics(&self, rows: ModelStatistics) {
        *self.durable.model_statistics.write() = rows;
        self.note_catalog_registry_changed();
    }

    fn memory_model_records(&self) -> uqa_storage::model_records::MemoryModelRecords {
        self.durable.model_records.read().clone()
    }
    fn publish_model_records(&self, rows: uqa_storage::model_records::MemoryModelRecords) {
        *self.durable.model_records.write() = rows;
    }
    fn model_resources(&self) -> Result<uqa_storage::read_control::StorageReadControl, SQLError> {
        self.query_retention_control()
    }

    fn publish_extensions(&self, rows: InstalledExtensions) {
        *self.durable.installed_extensions.write() = rows;
        self.note_catalog_registry_changed();
    }
}

impl ExtensionTransactions for Engine {
    fn record_grants(
        &self,
        targets: &uqa_execution::catalog::extensions::privileges::GrantTargets,
    ) -> Result<(), SQLError> {
        targets.publish(&self.catalog_execution(), self, self)
    }
    fn execute_extension(&self, command: &ExtensionStmt) -> Result<(), SQLError> {
        self.with_extension_context(|context| context.execute(command))
    }

    fn execute_model_procedure(
        &self,
        command: &uqa_execution::catalog::extensions::instances::ModelCommand,
    ) -> Result<(), SQLError> {
        self.with_extension_context(|context| context.execute_model(command))
    }
}

impl Engine {
    fn with_extension_context(
        &self,
        execute: impl FnOnce(&ExtensionContext<'_>) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        self.with_definition_publication(|engine| {
            let catalog = engine.catalog_execution();
            execute(&ExtensionContext {
                relocation: &|| uqa_execution::catalog::extensions::MemberRelocation {
                    catalog: &catalog,
                    support: engine,
                    routines: engine.routine_rename_context(),
                    types: engine.type_lifecycle_context(),
                    text_search: engine.text_search_context(),
                    collations: engine.collation_context(),
                },
                objects: ObjectAnnotationContext {
                    catalog: &catalog,
                    relations: engine,
                    shared: engine,
                    names: engine,
                    types: engine,
                    command: AnnotationCommand::Extension,
                },
                database: engine.database_privilege_inquiry(),
                roles: RoleLockContext {
                    roles: engine,
                    session: engine,
                },
                authority: engine,
                writer: engine,
                registry: engine,
                deletion: engine,
                notices: engine,
                statements: engine,
                session: engine,
            })
        })
    }
}

impl uqa_execution::catalog::publications::PublicationRegistry for Engine {
    fn publications(&self) -> uqa_sql::catalog::publications::Publications {
        self.durable.publications.read().clone()
    }

    fn publish_publications(&self, registry: uqa_sql::catalog::publications::Publications) {
        *self.durable.publications.write() = registry;
        self.note_catalog_registry_changed();
    }
}

impl Engine {
    pub(crate) fn publication_context(
        &self,
    ) -> uqa_execution::catalog::publications::PublicationContext<'_> {
        uqa_execution::catalog::publications::PublicationContext {
            catalog: self.catalog_execution(),
            database: self.database_privilege_inquiry(),
            roles: uqa_execution::catalog::security::roles::locking::RoleLockContext {
                roles: self,
                session: self,
            },
            authority: self,
            registry: self,
            deletion: self,
            notices: self,
            schema: self,
            bindings: self,
            locks: self,
            relations: self,
            writer: self,
        }
    }
}

impl uqa_execution::catalog::publications::PublicationTransactions for Engine {
    fn execute_publication(
        &self,
        statement: &uqa_sql::ast::PublicationStmt,
    ) -> Result<(), SQLError> {
        self.with_definition_publication(|engine| engine.publication_context().execute(statement))
    }
}

impl uqa_execution::catalog::subscriptions::SubscriptionRegistry for Engine {
    fn subscriptions(&self) -> uqa_sql::catalog::subscriptions::Subscriptions {
        self.durable.subscriptions.read().clone()
    }

    fn publish_subscriptions(&self, registry: uqa_sql::catalog::subscriptions::Subscriptions) {
        *self.durable.subscriptions.write() = registry;
        self.note_catalog_registry_changed();
    }
}

impl Engine {
    pub(crate) fn subscription_context(
        &self,
    ) -> uqa_execution::catalog::subscriptions::SubscriptionContext<'_, Self> {
        uqa_execution::catalog::subscriptions::SubscriptionContext {
            catalog: self.catalog_execution(),
            database: self.database_privilege_inquiry(),
            roles: uqa_execution::catalog::security::roles::locking::RoleLockContext {
                roles: self,
                session: self,
            },
            authority: self,
            registry: self,
            publisher: self.extensions.subscription_publisher.read().clone(),
            locks: self,
            relations: self,
            notices: self,
            writer: self,
        }
    }
}

impl Engine {
    /// Publish a local table synchronization step for the indicated subscription
    /// and relation OIDs. The worker's transaction owns the progress update.
    pub fn advance_subscription_relation(
        &self,
        subscription: std::num::NonZeroU32,
        relation: std::num::NonZeroU32,
        progress: crate::TableSyncProgress,
    ) -> Result<bool, SQLError> {
        self.with_implicit_definition_transaction(|engine| {
            engine
                .subscription_context()
                .advance_relation(subscription, relation, progress)
        })
    }
}

impl uqa_execution::catalog::subscriptions::SubscriptionTransactions for Engine {
    fn remove_subscription_table(
        &self,
        relation: &uqa_core::RelationIdentity,
    ) -> Result<(), SQLError> {
        self.subscription_context().remove_table(relation)
    }

    fn reassign_subscription(
        &self,
        oid: u32,
        owner: &uqa_sql::catalog::roles::identity::RoleBinding,
    ) -> Result<(), SQLError> {
        self.subscription_context().reassign_owner(oid, owner)
    }
    fn execute_subscription(
        &self,
        statement: &uqa_sql::ast::SubscriptionStmt,
        in_block: bool,
    ) -> Result<(), SQLError> {
        self.with_definition_publication(|engine| {
            engine.subscription_context().execute(statement, in_block)
        })
    }
}
