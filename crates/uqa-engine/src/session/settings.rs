//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Logical-session search path, PRNG, runtime variables, and DISCARD.

use super::{Engine, SQLError, StorageBackendResult};
use uqa_sql::catalog::languages::RoutineLanguage;

impl Engine {
    /// Return the current `search_path`.
    pub fn search_path(&self) -> Vec<String> {
        self.session.state.read().search_path.to_vec()
    }

    /// `LOAD 'library'`. The engine embeds Apache AGE and PL/pgSQL, so loading either succeeds as a no-op through every spelling `PostgreSQL` resolves against `$libdir`; any other library fails exactly like a missing shared object.
    pub fn load_library(&self, library: &str) -> Result<(), SQLError> {
        let requested = library.strip_prefix("$libdir/").unwrap_or(library);
        let base = requested.strip_suffix(".so").unwrap_or(requested);
        if base == "age" {
            return Ok(());
        }
        if base == RoutineLanguage::PLpgSQL.as_str() {
            self.load_language(&RoutineLanguage::PLpgSQL);
            return Ok(());
        }
        let path = if library.contains('/') {
            library.to_string()
        } else {
            format!("$libdir/{library}")
        };
        Err(SQLError::Routine {
            sqlstate: "58P01".into(),
            message: format!("could not access file \"{path}\": No such file or directory"),
        })
    }

    /// Load the library of `language` into the session, which defines its parameters: `PL/pgSQL` is the only embedded language whose library defines any.
    pub(crate) fn load_language(&self, language: &RoutineLanguage) {
        if let Some(library) = language.parameter_library() {
            self.load_parameter_library(library);
        }
    }

    /// First usable namespace on this logical session's explicit search path. A leading effective `pg_temp` creates the session's temporary namespace.
    pub fn current_schema_name(&self) -> StorageBackendResult<Option<String>> {
        self.current_schema_names(false)
            .map(|path| path.into_iter().next())
    }

    pub(crate) fn current_schema_name_in_execution(&self) -> StorageBackendResult<Option<String>> {
        self.current_schema_names_in_execution(false)
            .map(|path| path.into_iter().next())
    }

    /// Existing schemas with USAGE privilege in this logical session's search path. `PostgreSQL` implicitly searches `pg_catalog` unless it is already named explicitly.
    pub fn current_schema_names(
        &self,
        include_implicit: bool,
    ) -> StorageBackendResult<Vec<String>> {
        // Fetching the path can allocate the session's namespace pair. Even an in-memory call needs the transaction that owns the OIDs and locks.
        self.with_direct_query_snapshot(
            false,
            |engine| engine.current_schema_names_in_execution(include_implicit),
            |error| uqa_storage::StorageBackendError::backend("schema namespace", error),
        )
    }

    pub(crate) fn current_schema_names_in_execution(
        &self,
        include_implicit: bool,
    ) -> StorageBackendResult<Vec<String>> {
        self.catalog_execution()
            .fetch_search_path(include_implicit)
            .map_err(|error| uqa_storage::StorageBackendError::backend("schema namespace", error))
    }

    /// Draw every bit of one word from this logical session's PRNG.
    pub fn next_random_u64(&self) -> u64 {
        let mut state = self.session.random_state.lock();
        let s0 = state.s0;
        let mixed = state.s1 ^ s0;
        let value = s0.wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        state.s0 = s0.rotate_left(24) ^ mixed ^ (mixed << 16);
        state.s1 = mixed.rotate_left(37);
        value
    }

    /// Draw one value in `[0, 1)` from this logical session's PRNG.
    pub fn next_random_value(&self) -> f64 {
        let sample = self.next_random_u64() >> 12;
        sample as f64 * (1.0 / ((1_u64 << 52) as f64))
    }

    /// Reseed this logical session's PRNG. Equal seeds produce equal streams
    /// without changing any sibling session.
    pub fn set_random_seed(&self, seed: f64) -> Result<(), String> {
        if !seed.is_finite() || !(-1.0..=1.0).contains(&seed) {
            return Err(format!(
                "setseed parameter {seed} is out of allowed range [-1,1]"
            ));
        }
        let scaled = (((1_u64 << 52) - 1) as f64 * seed) as i64;
        *self.session.random_state.lock() = crate::random_state_from_seed(scaled as u64);
        Ok(())
    }

    /// Set the session's `search_path` to `path`, each schema quoted as an identifier needs, as `SET search_path TO` with those names does. An empty path finds unqualified names only in the system schemas.
    pub fn set_search_path(&self, path: &[String]) -> Result<(), SQLError> {
        let setting = path
            .iter()
            .map(|schema| uqa_sql::expr::quote_ident(schema))
            .collect::<Vec<_>>()
            .join(", ");
        self.set_runtime_parameter("search_path", Some(&setting), false)
    }

    /// Bound the memory each query workspace of this session may hold before it spills, in place of `work_mem`; `None` returns to `work_mem`. Unlike `work_mem`, whose minimum is `PostgreSQL`'s 64 kB, the bound may be as small as one byte, so that a host can make queries over little data spill.
    pub fn set_query_memory_limit(&self, bytes: Option<usize>) {
        self.session.query_memory_limit.store(
            bytes.map_or(0, |bytes| bytes.max(1)),
            std::sync::atomic::Ordering::Release,
        );
    }

    /// Apply `SET <name> [TO|=] <value>` for the session.
    pub fn set_variable(&self, name: &str, value: &str) -> Result<(), SQLError> {
        self.set_runtime_parameter(name, Some(value), false)
    }

    pub fn reset_variable(&self, name: &str) -> Result<(), SQLError> {
        self.set_runtime_parameter(name, None, false)
    }

    /// `RESET ALL`: every parameter except those `RESET ALL` leaves alone returns to the setting `RESET` restores.
    pub fn reset_all_variables(&self) {
        let search_path = self.reset_search_path();
        let mut session = self.session.state.write();
        session.session_vars.clear();
        session.parameter_scopes.reset_all();
        session.search_path = search_path.into();
        session.sql_statement_cache.clear();
    }

    /// The value of the parameter `name` as `SHOW` reports it; a name nothing defines is an error.
    pub fn show_variable(&self, name: &str) -> Result<String, SQLError> {
        self.session_execution_view().show_variable(name)
    }

    pub(crate) fn set_runtime_parameter(
        &self,
        name: &str,
        value: Option<&str>,
        local: bool,
    ) -> Result<(), SQLError> {
        use uqa_sql::semantics::parameters::ParameterAssignment;
        self.assign_runtime_parameter(
            name,
            value,
            if local {
                ParameterAssignment::Local
            } else {
                ParameterAssignment::Session
            },
        )
    }

    pub(crate) fn set_configured_parameter(&self, name: &str, value: &str) -> Result<(), SQLError> {
        self.assign_runtime_parameter(
            name,
            Some(value),
            uqa_sql::semantics::parameters::ParameterAssignment::Save,
        )
    }

    fn assign_runtime_parameter(
        &self,
        name: &str,
        value: Option<&str>,
        action: uqa_sql::semantics::parameters::ParameterAssignment,
    ) -> Result<(), SQLError> {
        use crate::state::RuntimeParameterValue;
        let key = crate::capabilities::session_parameters::parameter_key(name);
        let before = {
            let state = self.session.state.read();
            let setting = state.session_vars.get(&key).cloned();
            match key.as_str() {
                "search_path" => RuntimeParameterValue::SearchPath {
                    setting,
                    path: state.search_path.clone(),
                },
                "role" => RuntimeParameterValue::Role(state.authorization.selected().cloned()),
                "session_authorization" => RuntimeParameterValue::SessionAuthorization(
                    state.authorization.session().clone(),
                ),
                _ => RuntimeParameterValue::Setting(setting),
            }
        };
        let prior_role = (key == "session_authorization").then(|| {
            RuntimeParameterValue::Role(self.session.state.read().authorization.selected().cloned())
        });
        let authorization_default =
            if value.is_none() && matches!(key.as_str(), "role" | "session_authorization") {
                self.session
                    .parameters
                    .lock()
                    .startup_setting(&key)
                    .map(|(setting, _)| setting.to_owned())
            } else {
                None
            };
        if key == "session_authorization" {
            uqa_execution::catalog::security::role_lifecycle::set_session_authorization(
                &self.role_execution_context(),
                value.or(authorization_default.as_deref()),
            )?;
        } else if key == "role" {
            uqa_execution::catalog::security::role_lifecycle::set_role(
                &self.role_execution_context(),
                value.or(authorization_default.as_deref()),
            )?;
        } else if let Some(value) = value {
            self.assign_parameter(name, value)?;
        } else {
            self.reset_parameter(name)?;
        }
        // Every SQL statement runs in a transaction, its own when no block is open, which ends the statement's LOCAL assignments.
        let in_transaction = self.transaction_depth() != 0
            || self
                .runtime
                .sql_execution_depth
                .load(std::sync::atomic::Ordering::Relaxed)
                != 0;
        let mut state = self.session.state.write();
        if let Some(prior_role) = prior_role {
            if let Some(previous) =
                state
                    .parameter_scopes
                    .assigned("role".into(), prior_role, action, in_transaction)
            {
                restore_runtime_parameter(&mut state, "role", previous);
            }
        }
        if let Some(previous) =
            state
                .parameter_scopes
                .assigned(key.clone(), before, action, in_transaction)
        {
            // A LOCAL assignment outside any transaction lasts only for its own statement; the statement executor reports the warning.
            restore_runtime_parameter(&mut state, &key, previous);
        }
        Ok(())
    }

    pub(crate) fn restore_local_runtime_parameters(&self) {
        let mut state = self.session.state.write();
        let saved = state.parameter_scopes.finish_transaction();
        for (name, value) in saved {
            restore_runtime_parameter(&mut state, &name, value);
        }
    }

    pub(crate) fn work_mem_bytes(&self) -> Result<usize, SQLError> {
        self.query_runtime_view().work_mem_bytes()
    }

    pub(crate) fn session_replication_role_is_replica(&self) -> bool {
        self.session.setting("session_replication_role") == "replica"
    }

    pub(crate) fn session_replication_role_is_replica_with_control(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        control.check()?;
        if let Some(role) = self
            .session
            .state
            .read()
            .session_vars
            .get("session_replication_role")
        {
            return Ok(role == "replica");
        }
        Ok(self
            .session
            .parameters
            .lock()
            .startup_setting_with_control("session_replication_role", control)?
            .is_some_and(|role| role == "replica"))
    }

    /// Whether a query may project the values that indexes hold instead of reading documents, as `PostgreSQL`'s `enable_indexonlyscan` does.
    pub(crate) fn index_only_scans_enabled(&self) -> bool {
        self.session.setting("enable_indexonlyscan") == "on"
    }

    /// Whether `ASSERT` checks its condition (`plpgsql.check_asserts`), which applies once the session has loaded `PL/pgSQL`, as running an `ASSERT` has.
    pub(crate) fn plpgsql_asserts_enabled(&self) -> bool {
        self.session.setting("plpgsql.check_asserts") == "on"
    }

    /// Apply `DISCARD <target>`. `ALL` resets every kind of session state;
    /// the narrower
    /// variants are scoped accordingly.
    pub fn discard(&self, target: uqa_sql::ast::DiscardTarget) -> Result<(), SQLError> {
        use uqa_sql::ast::DiscardTarget;
        let _statement = self.lock_statement_gate();
        if target == DiscardTarget::All && self.in_transaction_block() {
            return Err(SQLError::Routine {
                sqlstate: "25001".into(),
                message: "DISCARD ALL cannot run inside a transaction block".into(),
            });
        }
        if matches!(target, DiscardTarget::All | DiscardTarget::Temp) {
            self.discard_temporary_objects()?;
            if self.transaction_depth() == 0 {
                self.row_locks.close_temporary_roles(self.session_id);
            }
        }
        if matches!(target, DiscardTarget::All | DiscardTarget::Sequences) {
            self.discard_sequence_session_values();
        }
        if target == DiscardTarget::All {
            if self.transaction_depth() == 0 {
                self.clear_notification_listener_without_transaction()?;
            } else {
                self.unlisten(None)?;
            }
        }
        let search_path = self.reset_search_path();
        let mut session = self.session.state.write();
        match target {
            DiscardTarget::All => {
                session.session_vars.clear();
                session.search_path = search_path.into();
                self.session.prepared.write().clear();
                self.invalidate_prepared_analysis();
                session.sql_statement_cache.clear();
                session.authorization.discard();
                drop(session);
                self.session.portals.lock().clear();
                return Ok(());
            }
            DiscardTarget::Plans => {
                self.invalidate_prepared_analysis();
                session.sql_statement_cache.clear();
            }
            DiscardTarget::Sequences | DiscardTarget::Temp => {}
        }
        Ok(())
    }

    pub(crate) fn discard_temporary_objects(&self) -> Result<(), SQLError> {
        use uqa_execution::schema::deletion::CatalogRemovalInputs;
        if !self.temporary_namespace_allocated() {
            return Ok(());
        }
        let schema = self.temporary_schema_name();
        self.with_definition_publication(|engine| {
            uqa_execution::schema::deletion::remove_namespace_members(
                &engine.catalog_removal_context(),
                &schema,
            )
        })
    }
}

pub(crate) fn restore_runtime_parameter(
    state: &mut crate::SessionState,
    name: &str,
    value: crate::state::RuntimeParameterValue,
) {
    use crate::state::RuntimeParameterValue;
    let setting = match value {
        RuntimeParameterValue::Setting(value) => value,
        RuntimeParameterValue::SearchPath { setting, path } => {
            state.search_path = path;
            state.sql_statement_cache.clear();
            setting
        }
        RuntimeParameterValue::SessionAuthorization(role) => {
            state.authorization.restore_session(role);
            state.sql_statement_cache.clear();
            return;
        }
        RuntimeParameterValue::Role(role) => {
            state.authorization.set_role(role);
            state.sql_statement_cache.clear();
            return;
        }
    };
    state
        .session_vars
        .retain(|key, _| !key.eq_ignore_ascii_case(name));
    if let Some(value) = setting {
        state.session_vars.insert(name.into(), value);
    }
}
