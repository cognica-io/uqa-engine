//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Compose scalar execution services from current session and catalog state.
use crate::{Engine, TableState};
use std::{collections::BTreeMap, sync::Arc};
use uqa_core::DocId;
use uqa_execution::catalog::replication_origins::{OriginChange, OriginRegistry};
use uqa_execution::query::{
    model_training::{ModelTrainingContext, TrainedModels, TrainingTable, TrainingTables},
    scalar_functions::{ScalarFunctionContext, ScalarSession},
    scalar_projection::AnalyzerRevisions,
};
use uqa_ml::DeepModel;
use uqa_sql::catalog::replication_origins::ReplicationOrigins;
use uqa_sql::SQLError;
use uqa_storage::{document_store::Document, StorageBackendResult};
impl OriginRegistry for Engine {
    fn with_origin_drop_wait<T>(&self, wait: impl FnOnce() -> T) -> T {
        self.session.with_activity_wait(
            uqa_sql::catalog::wait_events::BackendWait::ReplicationOriginDrop,
            wait,
        )
    }

    fn origin_progress(
        &self,
    ) -> uqa_execution::catalog::replication_origins::progress::Progress<'_> {
        uqa_execution::catalog::replication_origins::progress::Progress {
            locks: &self.row_locks,
            session: self.session_id,
            cancel: &self.runtime.cancellation,
            store: self.storage.origin_store(),
        }
    }

    fn origins(&self) -> ReplicationOrigins {
        self.durable.replication_origins.read().clone()
    }

    fn publish_origins(&self, next: ReplicationOrigins) {
        *self.durable.replication_origins.write() = next;
        self.note_catalog_registry_changed();
    }
}

impl ScalarSession for Engine {
    fn extension_publication(
        &self,
    ) -> &dyn uqa_execution::catalog::extensions::ExtensionPublication {
        self
    }
    fn replication_origin_command(
        &self,
        command: uqa_execution::catalog::replication_origins::progress::Command<'_>,
    ) -> Result<uqa_core::Value, SQLError> {
        self.origin_progress().run(self, command)
    }

    fn change_replication_origin(
        &self,
        change: OriginChange,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::Value, SQLError> {
        self.with_definition_publication(|engine| change.apply(engine, name, control))
    }

    fn backend_process_id(&self) -> i32 {
        self.backend_process_id()
    }
    fn blocking_pids(&self, process_id: i32) -> Result<Vec<i32>, SQLError> {
        self.row_locks.blocking_pids(process_id)
    }
    fn notify(&self, channel: &str, payload: &str) -> Result<(), SQLError> {
        self.notify(channel, payload)
    }
    fn notification_queue_usage(&self) -> Result<f64, SQLError> {
        self.notification_queue_usage()
    }
}
impl AnalyzerRevisions for Engine {
    fn analyzer_revision(&self, name: &str) -> Result<Arc<uqa_analysis::CompiledAnalyzer>, String> {
        self.resolve_analyzer_revision(name)
            .map_err(|error| error.to_string())
    }
}

struct TrainingTableState(Arc<TableState>);

impl TrainingTable for TrainingTableState {
    fn doc_ids(&self) -> StorageBackendResult<Vec<DocId>> {
        self.0.document_store.read().doc_ids()
    }
}

impl TrainingTables for Engine {
    fn training_table(
        &self,
        name: &str,
    ) -> StorageBackendResult<Option<Box<dyn TrainingTable + '_>>> {
        self.try_table(name).map(|table| {
            table.map(|state| Box::new(TrainingTableState(state)) as Box<dyn TrainingTable>)
        })
    }

    fn training_documents(
        &self,
        table: &str,
        doc_ids: &[DocId],
        projection: &[String],
    ) -> Result<BTreeMap<DocId, Document>, SQLError> {
        self.get_documents_with_materialized_projection(table, doc_ids, projection)
    }
}

impl TrainedModels for Engine {
    fn save_model(&self, name: &str, model: &DeepModel) -> Result<(), SQLError> {
        self.save_model(name, model)
    }
}

impl Engine {
    pub(crate) fn model_training_context(&self) -> ModelTrainingContext<'_> {
        ModelTrainingContext {
            tables: self,
            models: self,
        }
    }

    pub(crate) fn scalar_function_context(&self) -> ScalarFunctionContext<'_> {
        ScalarFunctionContext {
            catalog: self.catalog_execution(),
            sequences: self.sequence_introspection_context(),
            names: self,
            roles: self,
            database: self.database_privilege_inquiry(),
            schemas: self.schema_privilege_inquiry(),
            sequence_privileges: self.sequence_privilege_read_context(),
            tables: self.table_privilege_context(),
            session: self,
            graphs: self,
            large_objects: self.large_object_context(),
            models: self.model_training_context(),
            analyzers: self,
            runtime: self.query_runtime_view(),
        }
    }
}
