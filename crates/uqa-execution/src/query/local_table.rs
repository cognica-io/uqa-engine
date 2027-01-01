//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical scans over persisted rows, generated fields, recheck pins, and command overlays.

use crate::RowSchemaExecution;
use std::sync::Arc;
use uqa_core::Value;
use uqa_sql::catalog::table_definition::SharedTableDefinition;
use uqa_sql::{plan::source_projection::RelationMetadataProjection, ResultRow, SQLError};

mod borrowed;
mod command_scan;
mod production;
mod row_source;

pub type SharedLockOrigin = (crate::RowLockName, crate::RowLockName);

struct CandidateProjection {
    observation: Option<super::diagnostics::executions::IndexProjection>,
}

enum CandidateCursor {
    Selected {
        cursor: Box<super::SelectedIdCursor>,
        _memory: Option<uqa_core::memory::MemoryReservation>,
    },
    Ordered {
        cursor: Box<dyn uqa_storage::btree_index::OrderedIndexCursor>,
        order: crate::PhysicalOrder,
    },
}

pub struct LocalTableRowSource {
    candidate_projection: Option<CandidateProjection>,
    generated: crate::query::generated::GeneratedCatalog,
    statistics: crate::cumulative::access::RelationScan,
    scan_batch_bytes: usize,
    batch_layout: crate::spill::EncodedBatchLayout,
    shared_page_rows: usize,
    cancellation: uqa_core::CancellationToken,
    read_control: Option<uqa_storage::read_control::StorageReadControl>,
    serializable: crate::serializable::SerializableScan,
    table_name: String,
    table: Arc<dyn super::table_read::TableRead>,
    column_definitions: SharedTableDefinition<Vec<uqa_sql::ast::ColumnDef>>,
    columns: Vec<String>,
    schema: Vec<String>,
    physical_schema: crate::RowSchema,
    metadata: RelationMetadataProjection,
    table_oid: Option<Value>,
    predicate: Option<crate::ProjectedPredicate>,
    estimated_cardinality: u64,
    after: Option<uqa_core::DocId>,
    lock_origin: Option<SharedLockOrigin>,
    tuple_header_projection: super::document_projection::TupleHeaderProjection,
    recheck_pins: Option<Arc<Vec<crate::row_locks::recheck::RecheckDoc>>>,
    recheck_cursor: usize,
    /// The only identities the scan's filter admits, in ascending order, and the position of the next of them.
    candidates: Option<super::SelectedIds>,
    candidate_cursor: Option<CandidateCursor>,
    command_changes: Option<super::document_changes::DocumentChanges>,
    command_change_after: Option<uqa_core::DocId>,
    /// The next changes of the command scan after `command_change_after`, read a page at a time.
    command_change_page: std::collections::VecDeque<(uqa_core::DocId, bool)>,
    command_changes_exhausted: bool,
    command_base_after: Option<uqa_core::DocId>,
    command_base_ids: std::collections::VecDeque<uqa_core::DocId>,
    command_base_exhausted: bool,
    memory: Option<uqa_core::memory::MemoryReservation>,
}

/// One logical inheritance scan over independently stored physical tables.
/// Each child source retains its own lock origin and command overlay while the
/// SQL-visible row type remains the selected ancestor's row type.
pub struct HierarchyRowSource {
    sources: std::collections::VecDeque<LocalTableRowSource>,
    schema: Vec<String>,
    physical_schema: crate::RowSchema,
    estimated_cardinality: u64,
    _memory: Option<uqa_core::memory::MemoryReservation>,
}

impl HierarchyRowSource {
    pub fn new(sources: Vec<LocalTableRowSource>) -> Result<Self, SQLError> {
        let first = sources.first().ok_or_else(|| {
            SQLError::Internal("inheritance scan was built without a physical table".into())
        })?;
        let schema = first.schema.clone();
        let physical_schema = first.physical_schema.clone();
        let estimated_cardinality = sources
            .iter()
            .map(|source| source.estimated_cardinality)
            .sum();
        Ok(Self {
            sources: sources.into(),
            _memory: None,
            schema,
            physical_schema,
            estimated_cardinality,
        })
    }
}

impl crate::RowSource for HierarchyRowSource {
    fn schema(&self) -> &[String] {
        &self.schema
    }

    fn supports_batched_consumption(&self) -> bool {
        self.sources
            .iter()
            .all(crate::RowSource::supports_batched_consumption)
    }

    fn physical_schema(&self) -> Option<&crate::RowSchema> {
        Some(&self.physical_schema)
    }

    fn estimated_cardinality(&self) -> Option<u64> {
        Some(self.estimated_cardinality)
    }

    fn next_row(&mut self) -> crate::ExecResult<Option<ResultRow>> {
        Ok(self.next_batch(1)?.pop())
    }

    fn next_batch(&mut self, max_rows: usize) -> crate::ExecResult<Vec<ResultRow>> {
        let rows = self.next_physical_batch(max_rows)?;
        Ok(rows
            .iter()
            .map(|row| self.physical_schema.view(row).to_result_row())
            .collect())
    }

    fn next_physical_batch(
        &mut self,
        max_rows: usize,
    ) -> crate::ExecResult<Vec<crate::PhysicalRow>> {
        if max_rows == 0 {
            return Ok(Vec::new());
        }
        loop {
            let Some(source) = self.sources.front_mut() else {
                return Ok(Vec::new());
            };
            let batch = source.next_physical_rows_batch(max_rows)?;
            if batch.is_empty() {
                self.sources.pop_front();
            } else {
                return Ok(batch);
            }
        }
    }
}

pub struct LocalTableScanConfig {
    pub generated: crate::query::generated::GeneratedCatalog,
    pub cancellation: uqa_core::CancellationToken,
    pub serializable: Option<crate::serializable::SerializableRelationRead>,
    pub table_name: String,
    pub table: Arc<dyn super::table_read::TableRead>,
    pub column_definitions: SharedTableDefinition<Vec<uqa_sql::ast::ColumnDef>>,
    pub columns: Vec<String>,
    pub schema: Vec<String>,
    pub physical_schema: crate::RowSchema,
    pub metadata: RelationMetadataProjection,
    pub table_oid: Option<Value>,
    pub predicate: Option<crate::ProjectedPredicate>,
    pub estimated_cardinality: u64,
    pub lock_origin: Option<SharedLockOrigin>,
    pub tuple_header_projection: super::document_projection::TupleHeaderProjection,
    pub recheck_pins: Option<Arc<Vec<crate::row_locks::recheck::RecheckDoc>>>,
    /// The only identities the scan's filter admits, in ascending order.
    pub candidates: Option<super::SelectedIds>,
    pub command_changes: Option<super::document_changes::DocumentChanges>,
}

impl LocalTableRowSource {
    pub(crate) fn with_scan_statistics(
        self,
        tables: &dyn super::table_read::QueryTableAccess,
    ) -> Result<Self, uqa_sql::SQLError> {
        self.with_access(tables, None)
    }

    pub(super) fn with_access(
        mut self,
        tables: &dyn super::table_read::QueryTableAccess,
        ordered: Option<u16>,
    ) -> Result<Self, uqa_sql::SQLError> {
        let column =
            ordered.and_then(|attribute| self.column_definitions.get(usize::from(attribute)));
        if let Some(column) = column.filter(|column| {
            column.not_null
                && column.not_null_validated
                && uqa_sql::catalog::index::lookup::value_index_matches_column_order(column)
        }) {
            if let Some(position) = self.columns.iter().position(|field| field == &column.name) {
                if let Some(read) = tables.ordered_value_index(
                    &self.table_name,
                    &column.name,
                    &uqa_core::Predicate::IsNotNull,
                    false,
                )? {
                    self.candidate_cursor = Some(CandidateCursor::Ordered {
                        cursor: read.cursor,
                        order: crate::PhysicalOrder {
                            position,
                            descending: false,
                            nullable: false,
                            nulls_first: None,
                        },
                    });
                    self.statistics = tables.scan_statistics(self.table.as_ref(), read.source)?;
                    return Ok(self);
                }
            }
        }
        let source = self
            .candidates
            .as_ref()
            .map_or(crate::cumulative::access::ScanSource::Heap, |selected| {
                selected.source.clone()
            });
        self.statistics = tables.scan_statistics(self.table.as_ref(), source)?;
        Ok(self)
    }

    pub fn new(config: LocalTableScanConfig) -> Self {
        let tuple_header_projection = config
            .tuple_header_projection
            .for_columns(&config.columns, &config.column_definitions);
        Self {
            tuple_header_projection,
            memory: None,
            scan_batch_bytes: 64 * 1024 * 1024,
            batch_layout: crate::spill::EncodedBatchLayout::default(),
            shared_page_rows: 1,
            cancellation: config.cancellation,
            read_control: None,
            candidate_projection: None,
            statistics: crate::cumulative::access::RelationScan::default(),
            serializable: crate::serializable::SerializableScan::new(config.serializable),
            table_name: config.table_name,
            table: config.table,
            generated: config.generated,
            column_definitions: config.column_definitions,
            columns: config.columns,
            schema: config.schema,
            physical_schema: config.physical_schema,
            metadata: config.metadata,
            table_oid: config.table_oid,
            predicate: config.predicate,
            estimated_cardinality: config.estimated_cardinality,
            lock_origin: config.lock_origin,
            recheck_pins: config.recheck_pins,
            candidates: config.candidates,
            command_changes: config.command_changes,
            after: None,
            recheck_cursor: 0,
            candidate_cursor: None,
            command_change_after: None,
            command_change_page: std::collections::VecDeque::new(),
            command_changes_exhausted: false,
            command_base_after: None,
            command_base_ids: std::collections::VecDeque::new(),
            command_base_exhausted: false,
        }
    }

    /// Bound an ordered shared or borrowed projection batch without combining independently bounded child batches. The current row may exceed the allowance.
    pub fn with_scan_batch_bytes(mut self, bytes: usize) -> Self {
        self.scan_batch_bytes = bytes;
        self
    }

    pub(in crate::query) fn with_candidate_projection(
        mut self,
        covering: bool,
        observation: Option<super::diagnostics::executions::IndexProjection>,
    ) -> Self {
        self.candidate_projection = covering.then_some(CandidateProjection { observation });
        self
    }

    pub fn with_read_control(
        mut self,
        control: uqa_storage::read_control::StorageReadControl,
    ) -> Self {
        self.read_control = Some(control);
        self
    }

    fn tuple_headers(&self) -> super::document_projection::TupleHeaders<'_> {
        self.read_control.as_ref().map_or(
            super::document_projection::TupleHeaders::Stored,
            |control| super::document_projection::TupleHeaders::Live(&*self.table, control),
        )
    }
}

pub use row_source::table_lock_origin;
pub(crate) use row_source::table_lock_origin_with_control;
