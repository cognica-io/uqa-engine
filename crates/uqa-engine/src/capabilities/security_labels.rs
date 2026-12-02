//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind session-local providers and transactional label publication to the catalog executor.

use crate::Engine;
use std::sync::Arc;
use uqa_execution::catalog::security_labels::{
    SecurityLabelCheck, SecurityLabelContext, SecurityLabelPublication, SecurityLabelTransactions,
    SecurityLabelWrite,
};
use uqa_sql::{catalog::security_labels::SecurityLabels, SQLError};

impl Engine {
    /// Register a SECURITY LABEL provider in this session. The callback can reject a label or its removal by returning a SQL error.
    pub fn register_security_label_provider(
        &self,
        name: impl Into<String>,
        callback: impl Fn(SecurityLabelCheck<'_>) -> Result<(), SQLError> + Send + Sync + 'static,
    ) -> Result<(), SQLError> {
        self.session
            .security_label_providers
            .write()
            .register(name.into(), Arc::new(callback))
    }
}

impl SecurityLabelPublication for Engine {
    fn security_labels(&self) -> SecurityLabels {
        self.durable.security_labels.read().clone()
    }
    fn security_label_catalog(&self) -> Option<&dyn uqa_storage::CatalogFacade> {
        self.storage.catalog.as_deref()
    }
    fn security_labels_write(&self) -> Box<dyn std::ops::DerefMut<Target = SecurityLabels> + '_> {
        Box::new(self.durable.security_labels.write())
    }
    fn security_labels_changed(&self) {
        self.note_catalog_registry_changed();
    }
}

impl SecurityLabelTransactions for Engine {
    fn with_security_label_write(&self, write: SecurityLabelWrite<'_>) -> Result<(), SQLError> {
        self.with_implicit_definition_transaction(|engine| {
            write(&SecurityLabelContext {
                catalog: engine.catalog_execution(),
                providers: &engine.session.security_label_providers,
                relations: engine,
                shared: engine,
                names: engine,
                types: engine,
                publication: engine,
            })
        })
    }
}
