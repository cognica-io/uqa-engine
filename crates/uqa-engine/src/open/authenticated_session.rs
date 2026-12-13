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

/// Owns the database services used to accept authenticated clients. Opening the source itself creates no client connection.
#[derive(Clone)]
pub struct ClientSessionSource(pub(super) std::sync::Arc<Engine>);

impl From<std::sync::Arc<Engine>> for ClientSessionSource {
    fn from(database: std::sync::Arc<Engine>) -> Self {
        Self(database)
    }
}

impl ClientSessionSource {
    /// Apply the authenticated role, database CONNECT check and startup settings before handing the connection manager its protocol startup state.
    pub fn prepare_login<I, N, V>(
        &self,
        user: &str,
        database: &str,
        connection: crate::ClientConnection,
        parameters: impl FnOnce() -> Result<I, SQLError>,
    ) -> Result<ClientLogin, SQLError>
    where
        I: IntoIterator<Item = (N, V)>,
        N: AsRef<str>,
        V: AsRef<str>,
    {
        self.0
            .prepare_client_login(user, database, connection, parameters)
    }
}

/// An authenticated connection with its startup settings installed. Completing it runs the database's login handlers and yields the SQL session.
pub struct ClientLogin {
    engine: Engine,
}

/// Diagnostics from a rejected login, in the order the session produced them.
#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct ClientLoginError {
    #[source]
    pub error: SQLError,
    pub notices: Vec<uqa_sql::SQLNotice>,
}

impl ClientLogin {
    pub fn backend_process_id(&self) -> i32 {
        self.engine.backend_process_id()
    }

    pub fn cancellation_token(&self) -> uqa_core::CancellationToken {
        self.engine.cancellation_token()
    }

    pub fn show_variable(&self, name: &str) -> Result<String, SQLError> {
        self.engine.show_variable(name)
    }

    pub fn take_sql_notices(&self) -> Vec<uqa_sql::SQLNotice> {
        self.engine.take_sql_notices()
    }

    /// Run login handlers in one transaction. A rejected session releases its resources and returns any notices emitted before the error.
    pub fn finish(self) -> Result<Engine, ClientLoginError> {
        match self.engine.run_login_event() {
            Ok(()) => Ok(self.engine),
            Err(error) => Err(ClientLoginError {
                notices: self.engine.take_sql_notices(),
                error,
            }),
        }
    }
}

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
        self.prepare_client_login(user, uqa_sql::catalog::DATABASE_NAME, connection, || {
            Ok(std::iter::empty::<(&str, &str)>())
        })?
        .finish()
        .map_err(|failure| failure.error)
    }

    /// Select the database for a host-authenticated client, then read its startup parameters after role and CONNECT checks. An invalid parameter rejects the connection before a login handler can run.
    fn prepare_client_login<I, N, V>(
        &self,
        user: &str,
        database: &str,
        connection: crate::ClientConnection,
        parameters: impl FnOnce() -> Result<I, SQLError>,
    ) -> Result<ClientLogin, SQLError>
    where
        I: IntoIterator<Item = (N, V)>,
        N: AsRef<str>,
        V: AsRef<str>,
    {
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
        if database != uqa_sql::catalog::DATABASE_NAME {
            return Err(SQLError::Routine {
                sqlstate: "3D000".into(),
                message: format!("database \"{database}\" does not exist"),
            });
        }
        session.ensure_database_privilege(&identity, DatabaseACLPrivilege::Connect)?;
        {
            let mut state = session.session.state.write();
            state.authorization = SessionAuthorization::new(identity);
            state.sql_statement_cache.clear();
        }
        session.configure_client_login(connection, parameters()?)?;
        Ok(ClientLogin { engine: session })
    }

    pub(super) fn complete_client_login<N: AsRef<str>, V: AsRef<str>>(
        &self,
        connection: crate::ClientConnection,
        parameters: impl IntoIterator<Item = (N, V)>,
    ) -> Result<(), SQLError> {
        self.configure_client_login(connection, parameters)?;
        self.run_login_event()
    }

    fn configure_client_login<N: AsRef<str>, V: AsRef<str>>(
        &self,
        connection: crate::ClientConnection,
        parameters: impl IntoIterator<Item = (N, V)>,
    ) -> Result<(), SQLError> {
        for (name, value) in parameters {
            self.set_client_parameter(name.as_ref(), value.as_ref())?;
        }
        self.initialize_client_session(connection);
        Ok(())
    }

    /// A fresh memory database and a restore runtime publish their embedded session without executing stored functions.
    pub(super) fn initialize_client_session(&self, connection: crate::ClientConnection) {
        self.apply_login_settings();
        *self.session.activity_wait.lock() =
            Some(uqa_sql::catalog::wait_events::BackendWait::ClientRead);
        let connection =
            uqa_execution::catalog::activity::BackendConnection::Client(connection.into());
        let kind = connection.kind();
        *self.session.activity_connection.write() = Some(connection);
        self.session.cumulative.backend_connected(
            &self.statistics.cumulative,
            self.backend_process_id(),
            self.session_id,
            kind,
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
