//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Establish an independently authenticated database session.

use uqa_sql::ast::RoleAttribute;
use uqa_sql::catalog::roles::{identity::RoleBinding, session::SessionAuthorization};
use uqa_sql::SQLError;

use crate::Engine;
use uqa_sql::catalog::security::database::DatabaseACLPrivilege;

impl Engine {
    /// Open an independent session for a role authenticated by the embedding host. This checks role existence, LOGIN, and database CONNECT privileges; credential verification and connection limits belong to the host's connection manager.
    pub fn new_session_for_user(&self, user: &str) -> Result<Self, SQLError> {
        self.new_session_for_connection(user, crate::ClientConnection::default())
    }

    /// Open a session for a host-authenticated role and report the peer and security properties negotiated by its connection manager.
    pub fn new_session_for_connection(
        &self,
        user: &str,
        connection: crate::ClientConnection,
    ) -> Result<Self, SQLError> {
        self.new_session_for_connection_with_parameters(user, connection, &[])
    }

    /// Apply client startup parameters under the authenticated role before invoking login event handlers.
    pub fn new_session_for_connection_with_parameters(
        &self,
        user: &str,
        connection: crate::ClientConnection,
        parameters: &[(&str, &str)],
    ) -> Result<Self, SQLError> {
        let session = self
            .new_login_session()
            .map_err(|error| SQLError::Internal(format!("open authenticated session: {error}")))?;
        let identity = {
            let roles = session.durable.roles.read();
            let role = roles.get(user).ok_or_else(|| SQLError::Routine {
                sqlstate: "28000".into(),
                message: format!("role \"{user}\" does not exist"),
            })?;
            if !role.has(RoleAttribute::Login) {
                return Err(SQLError::Routine {
                    sqlstate: "28000".into(),
                    message: format!("role \"{user}\" is not permitted to log in"),
                });
            }
            RoleBinding::from_definition(role)?
        };
        session.ensure_database_privilege(&identity, DatabaseACLPrivilege::Connect)?;
        {
            let mut state = session.session.state.write();
            state.authorization = SessionAuthorization::new(identity);
            state.sql_statement_cache.clear();
        }
        session.complete_client_login(connection, parameters)?;
        Ok(session)
    }

    pub(super) fn complete_client_login(
        &self,
        connection: crate::ClientConnection,
        parameters: &[(&str, &str)],
    ) -> Result<(), SQLError> {
        for &(name, value) in parameters {
            self.set_client_parameter(name, value)?;
        }
        self.initialize_client_session(connection);
        self.run_login_event()
    }

    /// A fresh memory database and a restore runtime publish their embedded session without executing stored functions.
    pub(super) fn initialize_client_session(&self, connection: crate::ClientConnection) {
        self.apply_login_settings();
        *self.session.activity_wait.lock() =
            Some(uqa_sql::catalog::wait_events::BackendWait::ClientRead);
        *self.session.activity_connection.write() = Some(
            uqa_execution::catalog::activity::BackendConnection::Client(connection.into()),
        );
        self.session.publish_activity();
    }

    /// Apply the most specific saved value for each parameter once for this login.
    fn apply_login_settings(&self) {
        use crate::session::StartupSource;
        use uqa_sql::catalog::roles::settings::RoleSettingKey;

        let settings = self.durable.role_settings.read().clone();
        if settings.is_empty() {
            return;
        }
        let role = Some(
            self.session
                .state
                .read()
                .authorization
                .authenticated()
                .identity(),
        );
        let database = u32::try_from(uqa_sql::catalog::DATABASE_OID).expect("database OID");
        for (database, role, source) in [
            (database, role, StartupSource::DatabaseUser),
            (0, role, StartupSource::User),
            (database, None, StartupSource::Database),
            (0, None, StartupSource::Global),
        ] {
            let Some(values) = settings.get(&RoleSettingKey { database, role }) else {
                continue;
            };
            for (name, value) in &values.0 {
                if self
                    .session
                    .parameters
                    .lock()
                    .startup_setting(name)
                    .is_some()
                {
                    continue;
                }
                if let Err(error) = self.set_startup_parameter(name, value, source) {
                    self.push_sql_notice(
                        uqa_sql::SQLNotice::warning(error.to_string())
                            .with_sqlstate(error.sqlstate().unwrap_or("22023")),
                    );
                }
            }
        }
    }
}
