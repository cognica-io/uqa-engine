//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind role lifecycle consumers to live catalog guards, provider writes and session state.

use crate::{Engine, TableState};
use std::sync::Arc;
use uqa_core::RelationIdentity;
use uqa_execution::catalog::security::role_lifecycle::context::{
    RoleDefinitionWrite, RoleExecutionContext, RoleMembershipWrite, RolePublication, RoleRegistry,
};
use uqa_sql::catalog::roles::identity::RoleBinding;
use uqa_sql::catalog::roles::RoleReference;
use uqa_sql::catalog::roles::{RoleDefinitions, RoleMembershipCatalog, RoleMemberships};
use uqa_sql::catalog::security::database::DatabaseAuthority;
use uqa_sql::catalog::security::schema_registry::SchemaRegistry;
use uqa_sql::{
    catalog::{
        roles::{
            definition::{RoleNotices, RoleValidationContext},
            dependencies::context::{
                RoleDependencyCatalog, RoleDependencyRead, RoleTableSecurity, RoleTablesRead,
            },
        },
        security::{database::BoundDatabaseSecurity, BoundTableSecurity},
    },
    SQLError,
};
impl uqa_execution::catalog::security::role_lifecycle::owned::ReassignOwnedTransaction for Engine {
    fn reassign_owned(&self, statement: &uqa_sql::ast::ReassignOwnedStmt) -> Result<(), SQLError> {
        use uqa_execution::catalog::security::role_lifecycle::owned::ReassignOwnedContext;
        use uqa_execution::schema::deletion::CatalogRemovalInputs;

        self.with_definition_publication(|engine| {
            ReassignOwnedContext {
                roles: engine.role_execution_context(),
                objects: engine.catalog_removal_context(),
                tables: engine.table_ownership_context(),
                views: engine.view_alter_context(),
                foreign_tables: engine.foreign_table_alter_context(),
                sequences: engine.sequence_role_ownership_context(),
                schemas: engine.schema_owner_context(),
                routines: engine.routine_privilege_context(),
                types: engine.type_lifecycle_context(),
                statistics: engine.statistics_context(),
                publications: engine.publication_context(),
                subscriptions: engine,
                collations: engine.collation_context(),
                text_search: engine.text_search_context(),
                event_triggers: engine.database_event_trigger_context(),
                foreign: engine.foreign_creation_context(),
                database: engine.database_privilege_context(),
            }
            .execute(statement)
        })
    }
}

/// Keep the stored membership read guard while authorization observes this database's owner.
pub(crate) struct DatabaseMembershipRead<'a> {
    grants: parking_lot::MappedRwLockReadGuard<'a, RoleMemberships>,
    database: DatabaseAuthority,
}

impl RoleMembershipCatalog for DatabaseMembershipRead<'_> {
    fn grants(&self) -> &RoleMemberships {
        &self.grants
    }
    fn current_database(&self) -> Option<&BoundDatabaseSecurity> {
        Some(&self.database)
    }
}

impl crate::DurableCatalogState {
    pub(crate) fn role_catalog_snapshot(
        &self,
    ) -> uqa_execution::catalog::security::roles::persistence::RoleCatalogSnapshot {
        uqa_execution::catalog::security::roles::persistence::RoleCatalogSnapshot {
            roles: self.roles.snapshot(),
            memberships: self.role_memberships.snapshot(),
            database: self.database_security.snapshot(),
        }
    }

    pub(crate) fn database_memberships(&self) -> DatabaseMembershipRead<'_> {
        let grants = self.role_memberships.read();
        let database = self.database_security.read().clone();
        DatabaseMembershipRead { grants, database }
    }
}

impl uqa_execution::catalog::security::roles::RoleCatalogGuards for Engine {
    fn role_definitions(&self) -> uqa_execution::catalog::security::roles::RoleDefinitionRead<'_> {
        Box::new(self.durable.roles.read())
    }
    fn role_memberships(&self) -> uqa_execution::catalog::security::roles::RoleMembershipRead<'_> {
        Box::new(self.durable.database_memberships())
    }
    fn with_role_catalogs_with_control(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
        read: &mut uqa_sql::catalog::roles::guards::RoleCatalogVisitor<'_>,
    ) -> Result<(), SQLError> {
        control.check()?;
        let roles = self.durable.roles.read();
        let memberships = self.durable.database_memberships();
        read(&roles, &memberships)?;
        Ok(control.check()?)
    }
    fn inquiry_role_definitions(
        &self,
    ) -> Result<uqa_execution::catalog::security::roles::RoleDefinitionRead<'_>, SQLError> {
        use uqa_execution::catalog::security::roles::snapshot::read_role_snapshot;
        let session = self
            .open_independent_catalog_session(None)
            .map_err(|error| SQLError::Internal(format!("open role inquiry snapshot: {error}")))?;
        let snapshot = read_role_snapshot(
            self.durable.role_catalog_snapshot(),
            self.storage.catalog.as_deref(),
            session.as_ref(),
            self.versioned_backend_transactions(),
        )
        .map_err(|error| SQLError::Internal(format!("load role inquiry snapshot: {error}")))?;
        Ok(Box::new(snapshot.roles))
    }
}
impl uqa_sql::catalog::roles::RoleReferenceNames for Engine {
    fn security_restricted(&self) -> bool {
        self.session
            .state
            .read()
            .authorization
            .security_restricted()
    }
    fn outer_role(&self) -> RoleReference {
        RoleReference::Bound(self.session.state.read().authorization.outer().clone())
    }
    fn current_role(&self) -> RoleReference {
        Engine::current_role(self)
    }
    fn session_role(&self) -> RoleReference {
        Engine::session_role(self)
    }
    fn authenticated_role(&self) -> RoleReference {
        RoleReference::Bound(
            self.session
                .state
                .read()
                .authorization
                .authenticated()
                .clone(),
        )
    }
}

impl Engine {
    pub(crate) fn role_execution_context(&self) -> RoleExecutionContext<'_> {
        RoleExecutionContext {
            cancellation: &self.runtime.cancellation,
            password_settings: uqa_sql::catalog::roles::password::PasswordSettings {
                md5: self.session.setting("password_encryption") == "md5",
                iterations: self
                    .session
                    .setting("scram_iterations")
                    .parse()
                    .expect("validated SCRAM iteration count"),
                warn_md5: self.session.setting("md5_password_warnings") == "on",
            },
            analysis: RoleValidationContext {
                names: self,
                roles: self,
                notices: self,
            },
            registry: self,
            publication: self,
            dependencies: self,
            locks: self,
            temporary_roles: self,
        }
    }
}
impl RoleRegistry for Engine {
    fn write_roles(&self) -> RoleDefinitionWrite<'_> {
        Box::new(self.durable.roles.write())
    }
    fn write_memberships(&self) -> RoleMembershipWrite<'_> {
        Box::new(self.durable.role_memberships.write())
    }
}
impl RolePublication for Engine {
    fn prepare_writer(&self) -> Result<(), SQLError> {
        self.prepare_explicit_transaction_writer().map(|_| ())
    }
    fn persist_roles(
        &self,
        before: &RoleDefinitions,
        roles: &RoleDefinitions,
    ) -> Result<(), SQLError> {
        self.persist_roles_snapshot(before, roles)
    }
    fn persist_memberships(
        &self,
        before: &RoleMemberships,
        memberships: &RoleMemberships,
    ) -> Result<(), SQLError> {
        self.persist_role_memberships_snapshot(before, memberships)
    }
    fn catalog_changed(&self) {
        self.note_catalog_registry_changed();
    }
    fn set_current_role(&self, target: Option<RoleBinding>) {
        let mut state = self.session.state.write();
        state.authorization.set_role(target.map(Arc::new));
        state.sql_statement_cache.clear();
    }
    fn set_session_authorization(&self, target: RoleBinding) {
        let mut state = self.session.state.write();
        state.authorization.set_session(Arc::new(target));
        state.sql_statement_cache.clear();
    }
}
impl RoleNotices for Engine {
    fn notice(&self, notice: uqa_sql::SQLNotice) {
        self.push_sql_notice(notice);
    }
}
struct RoleTableRegistryRead<'a>(
    parking_lot::MappedRwLockReadGuard<'a, crate::state::TableRegistryMap>,
);
impl RoleTableSecurity for TableState {
    fn persistence(&self) -> uqa_sql::ast::RelationPersistence {
        self.persistence
    }
    fn security(&self) -> BoundTableSecurity {
        TableState::security(self)
    }
}
impl RoleTablesRead for RoleTableRegistryRead<'_> {
    fn iter(&self) -> Box<dyn Iterator<Item = (&RelationIdentity, &dyn RoleTableSecurity)> + '_> {
        Box::new(
            self.0
                .iter()
                .map(|(relation, table)| (relation, table.as_ref() as &dyn RoleTableSecurity)),
        )
    }
}
impl uqa_execution::catalog::security::role_lifecycle::context::RoleSharedDependencies for Engine {
    fn role_dependency_detail(
        &self,
        role: uqa_sql::catalog::roles::RoleIdentity,
    ) -> Result<Option<String>, SQLError> {
        uqa_execution::catalog::projection::role_dependency_detail(&self.catalog_execution(), role)
    }
}
impl RoleDependencyCatalog for Engine {
    fn database(&self) -> RoleDependencyRead<'_, BoundDatabaseSecurity> {
        Box::new(parking_lot::MappedRwLockReadGuard::map(
            self.durable.database_security.read(),
            AsRef::as_ref,
        ))
    }
    fn schemas(&self) -> RoleDependencyRead<'_, SchemaRegistry> {
        Box::new(self.durable.schemas.read())
    }
    fn tables(&self) -> Box<dyn RoleTablesRead + '_> {
        Box::new(RoleTableRegistryRead(self.storage.tables.read()))
    }
    fn views(&self) -> RoleDependencyRead<'_, uqa_sql::catalog::stored_view::ViewDefinitions> {
        Box::new(self.durable.views.read())
    }
    fn foreign_tables(
        &self,
    ) -> RoleDependencyRead<'_, uqa_sql::catalog::security::foreign_tables::ForeignTableSecurities>
    {
        Box::new(self.durable.foreign_catalog.security())
    }
    fn sequences(
        &self,
    ) -> RoleDependencyRead<'_, uqa_sql::catalog::security::sequence_registry::SequenceSecurities>
    {
        Box::new(self.durable.sequences.security())
    }
    fn routines(&self) -> RoleDependencyRead<'_, uqa_sql::routines::registry::RoutineRegistry> {
        Box::new(self.durable.sql_user_functions.read())
    }
    fn domains(
        &self,
    ) -> RoleDependencyRead<
        '_,
        uqa_sql::catalog::type_definitions::TypeDefinitions<uqa_sql::catalog::domain::StoredDomain>,
    > {
        Box::new(self.durable.domains.read())
    }
}

impl uqa_sql::catalog::roles::dependencies::context::TemporaryRoleDependencyCatalog for Engine {
    fn temporary_default_acls(&self) -> uqa_sql::catalog::security::default_acl::DefaultACLs {
        self.durable.default_acls.read().temporary_only()
    }
    fn temporary_namespace_allocated(&self) -> bool {
        self.session.state.read().temporary_namespace.is_some()
    }
}

impl uqa_execution::catalog::security::roles::temporary::TemporaryRoleDependencyReads for Engine {
    fn peer_temporary_role_reference(&self, oid: u32) -> Result<bool, SQLError> {
        self.row_locks.peer_temporary_role_reference(
            self.session_id,
            oid,
            &self.runtime.cancellation,
        )
    }
}

impl Engine {
    pub(crate) fn prepare_temporary_role_publication(
        &self,
    ) -> Result<
        Option<uqa_execution::row_locks::temporary_roles::TemporaryRolePublication<'_>>,
        SQLError,
    > {
        uqa_execution::catalog::security::roles::temporary::prepare_temporary_roles(
            uqa_execution::catalog::security::roles::temporary::TemporaryRoleContext {
                catalog: self,
                roles: self,
                manager: &self.row_locks,
                session: self.session_id,
                cancellation: &self.runtime.cancellation,
            },
        )
    }
}

impl uqa_execution::catalog::security::role_settings::RoleSettingsPublication for Engine {
    fn role_settings(&self) -> uqa_sql::catalog::roles::settings::RoleSettings {
        self.durable.role_settings.read().clone()
    }
    fn settings_catalog(&self) -> Option<&dyn uqa_storage::CatalogFacade> {
        self.storage.catalog.as_deref()
    }
    fn publish_role_settings(&self, value: uqa_sql::catalog::roles::settings::RoleSettings) {
        *self.durable.role_settings.write() = value;
        self.note_catalog_registry_changed();
    }
}
impl uqa_execution::catalog::security::role_settings::RoleSettingParameters for Engine {
    fn validate_role_parameter(&self, name: &str, value: Option<&str>) -> Result<String, SQLError> {
        self.checked_role_parameter(name, value)
    }
    fn show_role_parameter(&self, name: &str) -> Result<String, SQLError> {
        self.show_variable(name)
    }
}
impl uqa_execution::catalog::security::role_settings::RoleSettingsTransactions for Engine {
    fn with_role_settings_write(
        &self,
        write: uqa_execution::catalog::security::role_settings::RoleSettingsWrite<'_>,
    ) -> Result<(), SQLError> {
        self.with_implicit_definition_transaction(|engine| {
            write(
                &uqa_execution::catalog::security::role_settings::RoleSettingsContext {
                    roles: engine.role_execution_context(),
                    database: engine,
                    publication: engine,
                    parameters: engine,
                },
            )
        })
    }
}
