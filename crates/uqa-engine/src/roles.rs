//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! PostgreSQL-shaped logical roles and routine execution contexts.

use std::collections::BTreeMap;
use uqa_sql::catalog::roles::RoleReference;
use uqa_sql::catalog::roles::{RoleDefinitions, RoleMemberships};

use uqa_sql::catalog::roles::{memberships::role_is_superuser, session::SessionAuthorization};
use uqa_sql::semantics::parameters::{ParameterScope, ParameterScopes};
use uqa_sql::SQLError;

use crate::{statement_cache::StatementCacheCheckpoint, Engine, StorageBackendResult};
use uqa_execution::catalog::security::roles::persistence as role_catalog;

pub(crate) struct RoutineSessionStateGuard<'a> {
    engine: &'a Engine,
    saved: Option<RoutineParameterSnapshot>,
    sql_statement_cache: Option<StatementCacheCheckpoint>,
    parameter_scope: Option<ParameterScope>,
    restore_effective: bool,
}

struct RoutineParameterSnapshot {
    search_path: std::sync::Arc<Vec<String>>,
    session_vars: BTreeMap<String, String>,
    authorization: SessionAuthorization,
    parameter_scopes: ParameterScopes<crate::state::RuntimeParameterValue>,
}

pub(crate) use uqa_execution::routines::invocation::scopes::active_routine_reads_command_overlay;

impl RoutineSessionStateGuard<'_> {
    fn capture(engine: &Engine) -> RoutineSessionStateGuard<'_> {
        Self::from_state(engine, &engine.session.state.read(), None)
    }

    fn from_state<'a>(
        engine: &'a Engine,
        state: &crate::SessionState,
        sql_statement_cache: Option<StatementCacheCheckpoint>,
    ) -> RoutineSessionStateGuard<'a> {
        RoutineSessionStateGuard {
            engine,
            saved: Some(RoutineParameterSnapshot {
                search_path: state.search_path.clone(),
                session_vars: state.session_vars.clone(),
                authorization: state.authorization.clone(),
                parameter_scopes: state.parameter_scopes.clone(),
            }),
            sql_statement_cache,
            parameter_scope: None,
            restore_effective: false,
        }
    }

    pub(crate) fn finish(&mut self) {
        let saved = self.saved.take().expect("unfinished routine state guard");
        let mut state = self.engine.session.state.write();
        if let Some(scope) = self.parameter_scope.take() {
            for (name, value) in state.parameter_scopes.leave_function(scope) {
                crate::session::restore_runtime_parameter(&mut state, &name, value);
            }
        }
        if self.restore_effective {
            state
                .authorization
                .set_effective(saved.authorization.current().clone());
        }
    }
}

impl Drop for RoutineSessionStateGuard<'_> {
    fn drop(&mut self) {
        let Some(saved) = self.saved.take() else {
            return;
        };
        let mut state = self.engine.session.state.write();
        state.search_path = saved.search_path;
        state.session_vars = saved.session_vars;
        state.authorization = saved.authorization;
        state.parameter_scopes = saved.parameter_scopes;
        if let Some(cache) = self.sql_statement_cache.take() {
            state.sql_statement_cache.restore(&cache);
        } else {
            state.sql_statement_cache.clear();
        }
    }
}

impl Engine {
    pub(crate) fn current_role(&self) -> RoleReference {
        self.session_execution_view().current_role()
    }

    pub(crate) fn session_role(&self) -> RoleReference {
        self.session_execution_view().session_role()
    }

    pub(crate) fn current_user_is_superuser(&self) -> bool {
        let current = self.current_role();
        role_is_superuser(&self.durable.roles.read(), &current)
    }

    pub(crate) fn current_user_has_role_privileges(
        &self,
        target: &(impl uqa_sql::catalog::roles::identity::RoleSubject + ?Sized),
    ) -> bool {
        let current = self.current_role();
        let roles = self.durable.roles.read();
        let memberships = self.durable.database_memberships();
        role_inherits(&roles, &memberships, &current, target)
    }

    pub(crate) fn persist_roles_snapshot(
        &self,
        before: &RoleDefinitions,
        roles: &RoleDefinitions,
    ) -> Result<(), SQLError> {
        role_catalog::persist_roles(self.storage.catalog.as_deref(), before, roles)
    }

    pub(crate) fn persist_role_memberships_snapshot(
        &self,
        before: &RoleMemberships,
        memberships: &RoleMemberships,
    ) -> Result<(), SQLError> {
        role_catalog::persist_memberships(self.storage.catalog.as_deref(), before, memberships)
    }

    pub(crate) fn restore_roles_from_metadata(
        &self,
        catalog: &dyn crate::CatalogFacade,
        allow_migration: bool,
    ) -> StorageBackendResult<()> {
        let values = if allow_migration {
            role_catalog::restore_and_migrate(catalog)?
        } else {
            role_catalog::restore(catalog)?
        };
        *self.durable.roles.write() = values.roles;
        *self.durable.role_memberships.write() = values.memberships;
        Ok(())
    }

    pub(crate) fn with_current_user_context<T>(
        &self,
        current_user: &uqa_sql::catalog::roles::RoleReference,
        execute: impl FnOnce() -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        let _guard = self.routine_session_state_guard();
        let role = current_user.bind(&self.durable.roles.read())?;
        self.session
            .state
            .write()
            .authorization
            .set_effective(role.into());
        execute()
    }

    /// Restrict a stored index expression to the table owner and the system search path. The same saved session state spans nested calls and unwinds on error and cancellation.
    pub(crate) fn index_owner_guard(
        &self,
        table: &crate::TableState,
    ) -> Result<RoutineSessionStateGuard<'_>, SQLError> {
        use uqa_execution::routines::invocation::context::RoutineInvocationSession;
        let guard = self.routine_session_state_guard();
        self.set_current_user(table.role_owner())?;
        self.session
            .state
            .write()
            .authorization
            .restrict_operation();
        self.set_search_path(&uqa_sql::catalog::resolution::restricted_search_path())?;
        Ok(guard)
    }

    pub(crate) fn routine_session_state_guard(&self) -> RoutineSessionStateGuard<'_> {
        RoutineSessionStateGuard::capture(self)
    }

    pub(crate) fn routine_config_state_guard(&self) -> RoutineSessionStateGuard<'_> {
        let state = self.session.state.read();
        RoutineSessionStateGuard::from_state(
            self,
            &state,
            Some(state.sql_statement_cache.checkpoint()),
        )
    }

    pub(crate) fn routine_invocation_state_guard(
        &self,
        configured: bool,
        security_definer: bool,
    ) -> RoutineSessionStateGuard<'_> {
        let mut guard = RoutineSessionStateGuard::capture(self);
        if configured {
            guard.parameter_scope =
                Some(self.session.state.write().parameter_scopes.enter_function());
        }
        guard.restore_effective = security_definer;
        guard
    }
}

pub(crate) use uqa_sql::catalog::roles::role_inherits;
