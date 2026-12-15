//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database-level resource limits, installed before the initial client login.
//! Sessions opened against an active database inherit its established limits.

use super::{Engine, PersistentStorageProvider, StorageBackendResult};
use std::sync::Arc;
use uqa_sql::{
    semantics::parameters::{
        catalog::{
            find_parameter, DEFAULT_MAX_PREPARED_TRANSACTIONS, MAX_PREPARED_TRANSACTIONS_SETTING,
        },
        value::parse_setting,
    },
    SQLError,
};

#[derive(Default, Clone, Copy, Debug)]
pub struct DatabaseStartup {
    pub(crate) prepared_capacity: Option<usize>,
}

impl DatabaseStartup {
    /// Set the database's concurrent prepared transaction limit. SQL and client
    /// startup parameters cannot change this server setting.
    pub fn with_max_prepared_transactions(mut self, limit: u32) -> Result<Self, SQLError> {
        let parameter =
            find_parameter(MAX_PREPARED_TRANSACTIONS_SETTING).expect("declared server setting");
        parse_setting(parameter, &limit.to_string())?;
        self.prepared_capacity = Some(limit as usize);
        Ok(self)
    }

    pub fn in_memory(self) -> Result<Engine, SQLError> {
        let engine = Engine::new();
        engine.install_transaction_settings(self.prepared_capacity)?;
        Ok(engine)
    }

    pub fn from_persistent_provider(
        self,
        provider: Arc<dyn PersistentStorageProvider>,
        resources: Option<uqa_analysis::AnalyzerResources>,
        parameters: &[(&str, &str)],
    ) -> StorageBackendResult<Engine> {
        Engine::open_provider(
            provider,
            resources,
            super::lifecycle::ClientStartup::Connect(parameters, self),
        )
    }
}

impl Engine {
    /// The server settings shared by this database's sessions.
    #[must_use]
    pub fn database_startup(&self) -> DatabaseStartup {
        DatabaseStartup {
            prepared_capacity: self.row_locks.prepared_capacity(),
        }
    }

    pub(crate) fn install_transaction_settings(
        &self,
        requested: Option<usize>,
    ) -> Result<(), SQLError> {
        let limit = self.row_locks.start_prepared_transactions(requested)?;
        self.recover_prepared_transactions()?;
        if limit != DEFAULT_MAX_PREPARED_TRANSACTIONS as usize {
            self.session.parameters.lock().set_startup_setting(
                MAX_PREPARED_TRANSACTIONS_SETTING,
                limit.to_string(),
                crate::session::StartupSource::Server,
            );
        }
        Ok(())
    }
}
