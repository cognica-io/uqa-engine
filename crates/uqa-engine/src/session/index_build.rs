//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Attach the index build's heap and publication events to the current backend command.

use super::activity::SessionProgress;
use crate::Engine;
use uqa_execution::{
    catalog::activity::CommandProgress,
    schema::indexes::progress::{BuildEvent, IndexBuildProgress},
};
use uqa_sql::{
    catalog::{
        access_methods::AccessMethod,
        backend_progress::{
            create_index::{Command, Parameter},
            ProgressCommand,
        },
    },
    SQLError,
};
use uqa_storage::{StorageBackendError, StorageBackendResult};

struct SessionIndexBuild<'a> {
    engine: &'a Engine,
    activity: SessionProgress<'a>,
    method: AccessMethod,
    reads: uqa_storage::read_control::StorageReadControl,
}

impl Engine {
    pub(crate) fn begin_index_command(
        &self,
        table: &str,
        method: AccessMethod,
        command: Command,
        index: Option<i64>,
    ) -> Result<Option<Box<dyn IndexBuildProgress + '_>>, SQLError> {
        let table = self.require_table(table)?;
        let mut record =
            CommandProgress::new(ProgressCommand::CreateIndex, table.relation_oids().relation);
        record.parameters[Parameter::Command as usize] = command as i64;
        if let Some(index) = index {
            record.parameters[Parameter::IndexOID as usize] = index;
        }
        record.parameters[Parameter::AccessMethodOID as usize] = i64::from(method.oid.0);
        let Some(activity) = self.session.begin_progress(record) else {
            return Ok(None);
        };
        Ok(Some(Box::new(SessionIndexBuild {
            engine: self,
            activity,
            method,
            reads: self.query_retention_control()?,
        })))
    }
}

impl IndexBuildProgress for SessionIndexBuild<'_> {
    fn heap_scan(
        &self,
        table: &str,
    ) -> StorageBackendResult<(i64, uqa_core::memory::ProductionControl<'_>)> {
        let state = self
            .engine
            .require_table(table)
            .map_err(|error| StorageBackendError::backend("index heap relation", error))?;
        let blocks = self.engine.table_heap_blocks(&state, &self.reads)?;
        Ok((blocks, self.reads.production_control()))
    }

    fn location(
        &self,
        table: &str,
        id: uqa_core::DocId,
    ) -> StorageBackendResult<Option<uqa_core::TupleLocation>> {
        self.engine
            .get_query_document_metadata(table, id)
            .map(|metadata| metadata.and_then(uqa_storage::DocumentMetadata::tuple_location))
            .map_err(|error| StorageBackendError::backend("index heap location", error))
    }

    fn report(&self, event: BuildEvent) {
        self.activity
            .update(|record| event.publish(record, self.method));
    }
}
