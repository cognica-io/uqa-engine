//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Streaming scored-document input adapters.

mod borrowed;
mod capture;
mod deferred;
mod hierarchy;
mod indexed;
mod materialize;
mod projection;
mod public_result;

pub use capture::CapturedScoredEntries;
pub(crate) use capture::ScoredEntryCapture;
pub(in crate::query) use deferred::{defer_entries, DeferredOrder};
pub use hierarchy::HierarchyScoredDocumentSource;

/// One execution of already-bound retrieval work under the retained statement inputs.
pub type ScoredEntriesProducer<'a> =
    Box<dyn FnOnce() -> Result<ProducedScoredEntries, SQLError> + Send + 'a>;

pub enum ProducedScoredEntries {
    Materialized(Vec<ScoredEntry>),
    Captured(
        Box<CapturedScoredEntries>,
        crate::cumulative::access::RelationScan,
    ),
}

impl ProducedScoredEntries {
    pub(crate) fn estimated_cardinality(&self) -> usize {
        match self {
            Self::Materialized(entries) => entries.len(),
            Self::Captured(entries, _) => entries.estimated_cardinality(),
        }
    }
}

impl From<Vec<ScoredEntry>> for ProducedScoredEntries {
    fn from(entries: Vec<ScoredEntry>) -> Self {
        Self::Materialized(entries)
    }
}

use crate::{query::table_read::TableRead, row_locks::recheck::RecheckDoc, ExecResult};
use std::sync::Arc;
use uqa_core::ScoredEntry;
use uqa_core::{DocId, Value};
use uqa_sql::schema::columns::SystemAttribute;
use uqa_sql::semantics::SCORE_COLUMN;
use uqa_sql::{
    plan::source_projection::RelationMetadataProjection,
    semantics::{
        doc_id_value, DOC_ID_COLUMN, META_DOC_ID_COLUMN, META_QUALIFIER, META_SCORE_COLUMN,
        TABLE_OID_COLUMN,
    },
    ResultRow, SQLError,
};

pub enum ScoredInput {
    All,
    Candidates(super::SelectedIds),
    Entries {
        entries: Vec<ScoredEntry>,
        score_bearing: bool,
    },
}

#[derive(Clone, Copy)]
pub(super) enum ScoreOrigin {
    Unscored,
    Retrieval,
}

impl ScoreOrigin {
    fn from_score_bearing(score_bearing: bool) -> Self {
        if score_bearing {
            Self::Retrieval
        } else {
            Self::Unscored
        }
    }

    pub(super) fn is_retrieval(self) -> bool {
        matches!(self, Self::Retrieval)
    }
}

#[derive(Clone, Copy)]
pub(super) enum HiddenColumn {
    DocId,
    Score,
    TableOID,
}

impl HiddenColumn {
    const ALL: [Self; 3] = [Self::DocId, Self::Score, Self::TableOID];

    fn bit(self) -> u8 {
        match self {
            Self::DocId => 1,
            Self::Score => 2,
            Self::TableOID => 4,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::DocId => DOC_ID_COLUMN,
            Self::Score => SCORE_COLUMN,
            Self::TableOID => TABLE_OID_COLUMN,
        }
    }
}

/// Whether a column of a scan's schema is one the scan attaches from row metadata instead of reading it from the stored fields: `_doc_id`, `_score` or `tableoid` where the table declares no column of that name. A predicate pushed into the scan sees only the stored fields.
pub(crate) fn is_attached_metadata_column(
    column: &str,
    definitions: &[uqa_sql::ast::ColumnDef],
) -> bool {
    HiddenColumn::ALL
        .iter()
        .any(|hidden| hidden.name() == column)
        && !definitions
            .iter()
            .any(|definition| definition.name == column)
}

#[derive(Clone, Copy)]
pub(super) struct HiddenColumns(u8);

impl HiddenColumns {
    fn from_schema(
        schema: &[String],
        definitions: &[uqa_sql::ast::ColumnDef],
        score_origin: ScoreOrigin,
    ) -> Self {
        let mut columns = Self(0);
        for column in HiddenColumn::ALL {
            let user_column = definitions
                .iter()
                .any(|definition| definition.name == column.name());
            if !user_column && schema.iter().any(|candidate| candidate == column.name()) {
                columns.insert(column);
            }
        }
        if score_origin.is_retrieval()
            && !definitions
                .iter()
                .any(|definition| definition.name == SCORE_COLUMN)
        {
            columns.insert(HiddenColumn::Score);
        }
        columns
    }

    fn insert(&mut self, column: HiddenColumn) {
        self.0 |= column.bit();
    }

    pub(super) fn contains(self, column: HiddenColumn) -> bool {
        self.0 & column.bit() != 0
    }
}

#[derive(Clone, Copy)]
pub(super) struct ScoredRowMetadata {
    doc_id: DocId,
    score: f64,
    table_oid: Option<i64>,
    columns: HiddenColumns,
}

impl ScoredRowMetadata {
    fn projected_values(self) -> Result<[Option<Value>; 3], SQLError> {
        #[cfg(test)]
        METADATA_PREPARATIONS.with(|count| count.set(count.get() + 1));
        Ok([self.doc_id()?, self.score(), self.table_oid()])
    }

    pub(super) fn doc_id(self) -> Result<Option<Value>, SQLError> {
        self.columns
            .contains(HiddenColumn::DocId)
            .then(|| doc_id_value(self.doc_id))
            .transpose()
    }

    pub(super) fn score(self) -> Option<Value> {
        self.columns
            .contains(HiddenColumn::Score)
            .then_some(Value::Float(self.score))
    }

    pub(super) fn table_oid(self) -> Option<Value> {
        self.columns
            .contains(HiddenColumn::TableOID)
            .then(|| self.table_oid.map_or(Value::Null, Value::Int))
    }

    pub(super) fn insert_into(self, row: &mut ResultRow) -> Result<(), SQLError> {
        if let Some(value) = self.doc_id()? {
            row.insert(DOC_ID_COLUMN.into(), value);
        }
        if let Some(value) = self.score() {
            row.insert(SCORE_COLUMN.into(), value);
        }
        if let Some(value) = self.table_oid() {
            row.insert(TABLE_OID_COLUMN.into(), value);
        }
        Ok(())
    }
}

/// Scalar metadata carriers belong to the input batch. Each row updates only selected variable values; immutable table metadata and absent extras are reused.
struct ProjectedMetadata {
    values: [Option<Value>; 3],
}

impl ProjectedMetadata {
    fn for_row(&mut self, doc_id: DocId, score: f64) -> Result<&[Option<Value>], SQLError> {
        if self.values[0].is_some() {
            self.values[0] = Some(doc_id_value(doc_id)?);
        }
        if let Some(Value::Float(value)) = self.values[1].as_mut() {
            *value = score;
        }
        Ok(&self.values)
    }
}

#[cfg(test)]
thread_local! {
    static METADATA_PREPARATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl ScoredInput {
    pub fn entries(entries: Vec<ScoredEntry>, score_bearing: bool) -> Self {
        Self::Entries {
            entries,
            score_bearing,
        }
    }

    /// Discard rows whose score cannot reach a score-first SQL slice while
    /// retaining the complete boundary-score group for exact secondary
    /// ordering. The relational sort still chooses the final `LIMIT` rows.
    pub fn retain_top_scores_with_ties(&mut self, top_k: usize) {
        let Self::Entries {
            entries,
            score_bearing: true,
        } = self
        else {
            return;
        };
        if top_k == 0 {
            entries.clear();
            return;
        }
        if entries.len() <= top_k {
            return;
        }
        let (_, boundary, _) =
            entries.select_nth_unstable_by(top_k - 1, |a, b| b.score.total_cmp(&a.score));
        let cutoff = boundary.score;
        entries.retain(|entry| !entry.score.total_cmp(&cutoff).is_lt());
    }
}

pub struct ScoredDocumentSource {
    generated: crate::query::generated::GeneratedCatalog,
    statistics: crate::cumulative::access::RelationScan,
    index_read_control: uqa_storage::read_control::StorageReadControl,
    serializable: crate::serializable::SerializableScan,
    scan_batch_bytes: usize,
    batch_layout: crate::spill::EncodedBatchLayout,
    shared_page_rows: usize,
    table_name: String,
    table: Arc<dyn TableRead>,
    column_definitions: Vec<uqa_sql::ast::ColumnDef>,
    input: ScoredInputCursor,
    schema: crate::RowSchema,
    projected_fields: Vec<String>,
    projected_slots: Vec<crate::ProjectedValueSlot>,
    projection_properties: projection::ProjectionProperties,
    tuple_header_projection: super::document_projection::TupleHeaderProjection,
    predicate: Option<crate::ProjectedPredicate>,
    hidden_columns: HiddenColumns,
    metadata_doc_id_attribute: Option<uqa_sql::ast::InternalColumnRef>,
    metadata_score_attribute: Option<uqa_sql::ast::InternalColumnRef>,
    appended_doc_id_attribute: Option<uqa_sql::ast::InternalColumnRef>,
    appended_score_attribute: Option<uqa_sql::ast::InternalColumnRef>,
    table_oid: Option<i64>,
    ordering: Vec<crate::PhysicalOrder>,
    input_guarantees_presence: bool,
    /// The table's indexes hold every projected field, so rows are projected from index entries without reading a document.
    index_only: bool,
    projection_observation: Option<crate::query::diagnostics::executions::IndexProjection>,
    lock_origin: Option<crate::query::local_table::SharedLockOrigin>,
    recheck_pinned: bool,
    recheck_documents: std::collections::BTreeMap<DocId, Arc<uqa_storage::StoredDocument>>,
}

pub enum ScoredInputCursor {
    All { after: Option<DocId> },
    Entries(std::vec::IntoIter<ScoredEntry>),
    Captured(Box<CapturedScoredEntries>),
    Candidates(Box<super::SelectedIdCursor>),
    Ordered(Box<dyn uqa_storage::btree_index::OrderedIndexCursor>),
}

#[derive(Clone, Default)]
pub struct ScoredSourceAttributes {
    generated: super::generated::GeneratedCatalog,
    shared_score: Option<uqa_sql::ast::InternalColumnRef>,
    metadata: RelationMetadataProjection,
}

impl ScoredSourceAttributes {
    pub fn shared_score(
        column: uqa_sql::ast::InternalColumnRef,
        metadata: RelationMetadataProjection,
    ) -> Self {
        Self::for_scan(
            Some(column),
            metadata,
            super::generated::GeneratedCatalog::default(),
        )
    }

    pub(super) fn for_scan(
        shared_score: Option<uqa_sql::ast::InternalColumnRef>,
        metadata: RelationMetadataProjection,
        generated: super::generated::GeneratedCatalog,
    ) -> Self {
        Self {
            generated,
            shared_score,
            metadata,
        }
    }
}

fn expose_metadata_namespace(
    schema: &crate::RowSchema,
    doc_id: Option<uqa_sql::ast::InternalColumnRef>,
    score: Option<uqa_sql::ast::InternalColumnRef>,
) -> crate::RowSchema {
    let aliases = [
        doc_id.and_then(|column| {
            schema.internal_slot(column).map(|slot| {
                (
                    crate::ColumnIdentity::qualified(META_QUALIFIER, META_DOC_ID_COLUMN),
                    slot,
                    Some(uqa_sql::ast::ColumnType::BigInteger),
                )
            })
        }),
        score.and_then(|column| {
            schema.internal_slot(column).map(|slot| {
                (
                    crate::ColumnIdentity::qualified(META_QUALIFIER, META_SCORE_COLUMN),
                    slot,
                    Some(uqa_sql::ast::ColumnType::DoublePrecision),
                )
            })
        }),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    if aliases.is_empty() {
        schema.clone()
    } else {
        crate::RowSchema::with_physical_identity_aliases(schema, &aliases)
    }
}

fn bind_structural_metadata_attribute(
    schema: &crate::RowSchema,
    hidden_columns: HiddenColumns,
    hidden: HiddenColumn,
    column: uqa_sql::ast::InternalColumnRef,
    ty: uqa_sql::ast::ColumnType,
) -> (crate::RowSchema, bool) {
    if hidden_columns.contains(hidden) {
        let position = schema
            .position(hidden.name())
            .expect("requested source metadata must have a logical position");
        let slot = schema
            .physical_slot(position)
            .expect("requested source metadata must have a physical slot");
        return (
            crate::RowSchema::with_physical_internal_aliases(schema, &[(column, slot, Some(ty))]),
            false,
        );
    }
    (
        crate::RowSchema::append_internal_typed(schema, &[(column, Some(ty))]),
        true,
    )
}

impl ScoredDocumentSource {
    pub fn new(
        table_name: &str,
        table: Arc<dyn TableRead>,
        input: ScoredInput,
        schema: Vec<String>,
        ordered_primary_key: Option<String>,
        predicate: Option<crate::ProjectedPredicate>,
    ) -> Self {
        Self::new_with_metadata(
            table_name,
            table,
            input,
            schema,
            ordered_primary_key,
            predicate,
            RelationMetadataProjection::default(),
        )
    }

    pub fn new_with_metadata(
        table_name: &str,
        table: Arc<dyn TableRead>,
        input: ScoredInput,
        schema: Vec<String>,
        ordered_primary_key: Option<String>,
        predicate: Option<crate::ProjectedPredicate>,
        metadata: RelationMetadataProjection,
    ) -> Self {
        Self::new_configured(
            table_name,
            table,
            input,
            schema,
            ordered_primary_key,
            predicate,
            ScoredSourceAttributes {
                metadata,
                ..ScoredSourceAttributes::default()
            },
        )
    }

    /// Build one physical scored source while optionally sharing the opaque score attribute with sibling scans that form one logical relation.
    #[expect(
        clippy::too_many_lines,
        reason = "preserves SELECT schema and row identity"
    )]
    pub fn new_configured(
        table_name: &str,
        table: Arc<dyn TableRead>,
        input: ScoredInput,
        mut schema: Vec<String>,
        ordered_primary_key: Option<String>,
        predicate: Option<crate::ProjectedPredicate>,
        attributes: ScoredSourceAttributes,
    ) -> Self {
        let ScoredSourceAttributes {
            generated,
            shared_score: score_column,
            metadata,
        } = attributes;
        // Projection pruning may remove the primary-key column. An ordering
        // property is only meaningful when the ordered value is present in
        // the physical output schema.
        let ordered_primary_key = ordered_primary_key
            .and_then(|column| schema.iter().position(|candidate| candidate == &column));
        let (input, score_origin, ordering, input_guarantees_presence) = match input {
            ScoredInput::All => (
                ScoredInputCursor::All { after: None },
                ScoreOrigin::Unscored,
                ordered_primary_key
                    .filter(|_| table.read_documents().ids_follow_tuple_order())
                    .into_iter()
                    .map(|position| crate::PhysicalOrder {
                        position,
                        descending: false,
                        nulls_first: None,
                        nullable: false,
                    })
                    .collect(),
                true,
            ),
            ScoredInput::Candidates(ids) => (
                ScoredInputCursor::Candidates(Box::new(ids.cursor())),
                ScoreOrigin::Unscored,
                ordered_primary_key
                    .filter(|_| ids.ascending)
                    .into_iter()
                    .map(|position| crate::PhysicalOrder {
                        position,
                        descending: false,
                        nulls_first: None,
                        nullable: false,
                    })
                    .collect(),
                false,
            ),
            ScoredInput::Entries {
                entries,
                score_bearing,
            } => {
                let doc_ids_are_ordered = entries
                    .windows(2)
                    .all(|pair| pair[0].doc_id <= pair[1].doc_id);
                let ordering = if doc_ids_are_ordered {
                    ordered_primary_key
                        .into_iter()
                        .map(|position| crate::PhysicalOrder {
                            position,
                            descending: false,
                            nulls_first: None,
                            nullable: false,
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                (
                    ScoredInputCursor::Entries(entries.into_iter()),
                    ScoreOrigin::from_score_bearing(score_bearing),
                    ordering,
                    false,
                )
            }
        };
        let column_definitions = table.column_definitions();
        let hidden_columns = HiddenColumns::from_schema(&schema, &column_definitions, score_origin);
        for column in HiddenColumn::ALL {
            if hidden_columns.contains(column)
                && !schema.iter().any(|candidate| candidate == column.name())
            {
                schema.push(column.name().to_string());
            }
        }
        let projected_fields = schema
            .iter()
            .filter(|column| !is_attached_metadata_column(column, &column_definitions))
            .cloned()
            .collect::<Vec<_>>();
        let extra_columns = HiddenColumn::ALL.map(HiddenColumn::name);
        let projected_slots =
            crate::ProjectedValueSlot::compile(&schema, &projected_fields, &extra_columns);
        let projection_properties = projection::ProjectionProperties::new(
            &column_definitions,
            &projected_fields,
            &projected_slots,
        );
        let wildcard_hidden = schema
            .iter()
            .enumerate()
            .filter_map(|(position, name)| {
                ((SystemAttribute::row_attribute(name).is_some()
                    && !column_definitions
                        .iter()
                        .any(|definition| &definition.name == name))
                    || HiddenColumn::ALL.iter().any(|hidden| {
                        hidden_columns.contains(*hidden) && name.as_str() == hidden.name()
                    }))
                .then_some(position)
            })
            .collect::<Vec<_>>();
        let schema = crate::RowSchema::with_column_metadata(
            None,
            schema.into_iter().map(|column| {
                let definition = column_definitions
                    .iter()
                    .find(|definition| definition.name == column);
                let ty =
                    definition
                        .map(|definition| definition.ty.clone())
                        .or(match column.as_str() {
                            DOC_ID_COLUMN => Some(uqa_sql::ast::ColumnType::BigInteger),
                            SCORE_COLUMN => Some(uqa_sql::ast::ColumnType::DoublePrecision),
                            name => SystemAttribute::row_attribute(name)
                                .map(|attr| attr.column_type().clone()),
                        });
                (
                    column,
                    ty,
                    definition.and_then(|definition| definition.collation_oid),
                )
            }),
        );
        let schema = crate::RowSchema::with_wildcard_hidden_positions(&schema, wildcard_hidden);
        let mut schema = schema;
        let mut metadata_doc_id_attribute = None;
        let mut metadata_score_attribute = None;
        let mut appended_doc_id_attribute = None;
        let mut appended_score_attribute = None;
        if metadata.includes_doc_id() {
            let column = uqa_sql::ast::InternalRelationId::allocate().column(0);
            metadata_doc_id_attribute = Some(column);
            let (bound, appended) = bind_structural_metadata_attribute(
                &schema,
                hidden_columns,
                HiddenColumn::DocId,
                column,
                uqa_sql::ast::ColumnType::BigInteger,
            );
            schema = bound;
            appended_doc_id_attribute = appended.then_some(column);
        }
        if score_origin.is_retrieval() || metadata.includes_score() {
            let column = score_column
                .unwrap_or_else(|| uqa_sql::ast::InternalRelationId::allocate().column(0));
            if metadata.includes_score() {
                metadata_score_attribute = Some(column);
            }
            let (bound, appended) = bind_structural_metadata_attribute(
                &schema,
                hidden_columns,
                HiddenColumn::Score,
                column,
                uqa_sql::ast::ColumnType::DoublePrecision,
            );
            schema = bound;
            appended_score_attribute = appended.then_some(column);
            if score_origin.is_retrieval() {
                schema = crate::RowSchema::with_score_source(&schema, None, column);
            }
        }
        schema =
            expose_metadata_namespace(&schema, metadata_doc_id_attribute, metadata_score_attribute);
        Self {
            scan_batch_bytes: 64 * 1024 * 1024,
            batch_layout: crate::spill::EncodedBatchLayout::default(),
            index_read_control: uqa_storage::read_control::StorageReadControl::with_limit(
                64 * 1024,
            ),
            shared_page_rows: 1,
            table_name: table_name.to_string(),
            table,
            column_definitions,
            generated,
            input,
            schema,
            projected_fields,
            projected_slots,
            projection_properties,
            tuple_header_projection:
                crate::query::document_projection::TupleHeaderProjection::ValuesOnly,
            predicate,
            hidden_columns,
            metadata_doc_id_attribute,
            metadata_score_attribute,
            appended_doc_id_attribute,
            appended_score_attribute,
            table_oid: None,
            ordering,
            input_guarantees_presence,
            index_only: false,
            projection_observation: None,
            lock_origin: None,
            recheck_pinned: false,
            recheck_documents: std::collections::BTreeMap::new(),
            statistics: crate::cumulative::access::RelationScan::default(),
            serializable: crate::serializable::SerializableScan::default(),
        }
    }

    /// Fill a prepared retrieval source before its first read, preserving its bound score attribute and row schema. Candidate ordering is determined only by the evaluated retrieval.
    pub(in crate::query) fn with_retrieval_entries(mut self, entries: Vec<ScoredEntry>) -> Self {
        self.input = ScoredInputCursor::Entries(entries.into_iter());
        self.input_guarantees_presence = false;
        self.ordering.clear();
        self
    }

    pub(in crate::query) fn with_captured_entries(
        mut self,
        entries: Box<CapturedScoredEntries>,
        statistics: crate::cumulative::access::RelationScan,
    ) -> Self {
        self.statistics = statistics;
        self.input = ScoredInputCursor::Captured(entries);
        self.input_guarantees_presence = false;
        self.ordering.clear();
        self
    }

    pub(in crate::query) fn with_ordered_index(
        mut self,
        cursor: Box<dyn uqa_storage::btree_index::OrderedIndexCursor>,
        key: &str,
        descending: bool,
    ) -> Self {
        self.input = ScoredInputCursor::Ordered(cursor);
        self.ordering = self
            .schema
            .unqualified_position(key)
            .into_iter()
            .map(|position| crate::PhysicalOrder {
                position,
                descending,
                nullable: false,
                nulls_first: None,
            })
            .collect();
        self
    }

    pub(super) fn with_scan_statistics(
        mut self,
        statistics: crate::cumulative::access::RelationScan,
    ) -> Self {
        self.statistics = statistics;
        self
    }

    pub fn with_serializable_read(
        mut self,
        read: Option<crate::serializable::SerializableRelationRead>,
    ) -> Self {
        self.serializable = crate::serializable::SerializableScan::new(read);
        self
    }

    /// Bound the bytes retained by an ordered shared or borrowed document cursor. The current row may exceed the allowance; the next row belongs to the next batch.
    pub fn with_scan_batch_bytes(mut self, bytes: usize) -> Self {
        self.scan_batch_bytes = bytes;
        self
    }

    /// Project rows from the index entries the table holds for every projected field. A row-locking read and a pinned recheck still read their documents.
    pub(super) fn with_projection_observation(
        mut self,
        observation: Option<crate::query::diagnostics::executions::IndexProjection>,
    ) -> Self {
        self.projection_observation = observation;
        self
    }

    pub fn with_index_only(mut self, index_only: bool) -> Self {
        self.index_only = index_only;
        self
    }

    pub fn with_index_read_control(
        mut self,
        control: uqa_storage::read_control::StorageReadControl,
    ) -> Self {
        self.index_read_control = control;
        self
    }

    pub fn with_lock_origin(
        mut self,
        origin: Option<crate::query::local_table::SharedLockOrigin>,
    ) -> Self {
        self.lock_origin = origin;
        self
    }

    pub fn with_table_oid(mut self, table_oid: i64) -> Self {
        self.table_oid = Some(table_oid);
        self
    }

    /// Pin this scan to a tuple-local recheck candidate's tuples. A ranked input (retrieval predicate) was re-executed against the latest index state when the recheck rebuilt the scan, so a pinned tuple survives only if the retrieval still matches it, exactly like `PostgreSQL` re-evaluating the WHERE clause on the substituted tuple; its score is the re-executed retrieval score. A plain scan input keeps every pinned tuple and lets the residual predicates decide.
    pub fn with_recheck_pins(
        mut self,
        pins: Option<Arc<Vec<RecheckDoc>>>,
    ) -> Result<Self, SQLError> {
        let Some(pins) = pins else {
            return Ok(self);
        };
        let mut selected = pins
            .iter()
            .map(|pin| (pin.doc_id, None))
            .collect::<std::collections::BTreeMap<_, _>>();
        let indexed = match &mut self.input {
            ScoredInputCursor::Captured(entries) => {
                for entry in entries.by_ref() {
                    let entry = entry?;
                    if let Some(score) = selected.get_mut(&entry.doc_id) {
                        *score = Some(entry.score);
                    }
                }
                true
            }
            ScoredInputCursor::Entries(entries) => {
                for entry in entries.by_ref() {
                    if let Some(score) = selected.get_mut(&entry.doc_id) {
                        *score = Some(entry.score);
                    }
                }
                true
            }
            ScoredInputCursor::Candidates(ids) => {
                for id in ids.by_ref() {
                    if let Some(score) = selected.get_mut(&id?) {
                        *score = Some(0.0);
                    }
                }
                true
            }
            ScoredInputCursor::All { .. } | ScoredInputCursor::Ordered(_) => false,
        };
        let entries = pins
            .iter()
            .filter_map(|pin| {
                let score = if indexed {
                    selected.get(&pin.doc_id).copied().flatten()
                } else {
                    Some(0.0)
                };
                score.map(|score| ScoredEntry {
                    doc_id: pin.doc_id,
                    score,
                })
            })
            .collect::<Vec<_>>();
        if !entries
            .windows(2)
            .all(|pair| pair[0].doc_id <= pair[1].doc_id)
        {
            self.ordering.clear();
        }
        self.recheck_documents = pins
            .iter()
            .filter_map(|pin| {
                pin.document
                    .as_ref()
                    .map(|document| (pin.doc_id, Arc::clone(document)))
            })
            .collect();
        self.recheck_pinned = true;
        self.input = ScoredInputCursor::Entries(entries.into_iter());
        Ok(self)
    }

    /// Bind every visible column to its relation without changing public labels or copying values.
    pub fn with_qualifier(mut self, qualifier: &str) -> Self {
        self.schema = crate::RowSchema::with_relation_qualifier(&self.schema, qualifier);
        self.schema = expose_metadata_namespace(
            &self.schema,
            self.metadata_doc_id_attribute,
            self.metadata_score_attribute,
        );
        self
    }

    /// Open document fields are explicitly addressable without expanding the source's declared wildcard row.
    pub fn without_wildcard_columns(mut self) -> Self {
        self.schema = crate::RowSchema::with_wildcard_hidden_positions(
            &self.schema,
            0..self.schema.columns().len(),
        );
        self
    }

    /// Keep the catalog's whole-row identity alongside selected fields and hidden retrieval metadata.
    pub fn with_row_type(
        mut self,
        qualifier: &str,
        row_type: Option<uqa_sql::ColumnType>,
    ) -> Result<Self, uqa_sql::SQLError> {
        if let Some(row_type) = row_type {
            self.schema = self.schema.with_relation_row_type(qualifier, row_type)?;
        }
        Ok(self)
    }

    fn row_metadata(&self, doc_id: DocId, score: f64) -> ScoredRowMetadata {
        ScoredRowMetadata {
            doc_id,
            score,
            table_oid: self.table_oid,
            columns: self.hidden_columns,
        }
    }

    fn projected_metadata(&self) -> Result<ProjectedMetadata, SQLError> {
        Ok(ProjectedMetadata {
            values: self.row_metadata(0, 0.0).projected_values()?,
        })
    }

    fn append_metadata_attributes(
        &self,
        row: crate::PhysicalRow,
        doc_id: DocId,
        score: f64,
    ) -> Result<crate::PhysicalRow, SQLError> {
        let mut values = Vec::with_capacity(2);
        if self.appended_doc_id_attribute.is_some() {
            values.push(doc_id_value(doc_id)?);
        }
        if self.appended_score_attribute.is_some() {
            values.push(Value::Float(score));
        }
        Ok(if values.is_empty() {
            row
        } else {
            row.append_values(values)
        })
    }

    /// An empty projection with no row identity, filter or header cannot
    /// distinguish two visible rows. Ordering their physical addresses
    /// would require fetching a header for every row on persistent stores.
    fn rows_are_interchangeable(&self) -> bool {
        self.schema.columns().is_empty()
            && self.predicate.is_none()
            && self.lock_origin.is_none()
            && !self.recheck_pinned
            && !self.requires_materialization()
            && self.metadata_doc_id_attribute.is_none()
            && self.metadata_score_attribute.is_none()
            && self.appended_doc_id_attribute.is_none()
            && self.appended_score_attribute.is_none()
    }

    fn next_entries(&mut self, max_rows: usize) -> Result<Vec<ScoredEntry>, SQLError> {
        if max_rows == 0 {
            return Ok(Vec::new());
        }
        self.statistics.begin();
        match &mut self.input {
            ScoredInputCursor::Captured(entries) => entries
                .by_ref()
                .take(max_rows)
                .map(|entry| {
                    let entry = entry?;
                    self.serializable.observe_row(entry.doc_id)?;
                    Ok(entry)
                })
                .collect(),
            ScoredInputCursor::Ordered(cursor) => cursor
                .next_ids(max_rows)
                .map_err(|error| {
                    crate::storage_errors::storage_error("read ordered index", &error)
                })?
                .into_iter()
                .map(|doc_id| {
                    self.serializable.observe_row(doc_id)?;
                    Ok(ScoredEntry { doc_id, score: 0.0 })
                })
                .collect(),
            ScoredInputCursor::Candidates(ids) => ids
                .by_ref()
                .take(max_rows)
                .map(|id| {
                    let doc_id = id?;
                    self.serializable.observe_row(doc_id)?;
                    Ok(ScoredEntry { doc_id, score: 0.0 })
                })
                .collect(),
            ScoredInputCursor::Entries(entries) => {
                for entry in entries.as_slice().iter().take(max_rows) {
                    self.serializable.observe_row(entry.doc_id)?;
                }
                Ok(entries.by_ref().take(max_rows).collect())
            }
            ScoredInputCursor::All { after } => {
                self.serializable.observe_relation()?;
                let doc_ids = self
                    .table
                    .read_documents()
                    .next_doc_ids(*after, max_rows)
                    .map_err(|error| {
                        SQLError::Internal(format!(
                            "scan document ids for `{}`: {error}",
                            self.table_name
                        ))
                    })?;
                if let Some(doc_id) = doc_ids.last() {
                    *after = Some(*doc_id);
                }
                Ok(doc_ids
                    .into_iter()
                    .map(|doc_id| ScoredEntry { doc_id, score: 0.0 })
                    .collect())
            }
        }
    }
}

impl crate::RowSource for ScoredDocumentSource {
    fn schema(&self) -> &[String] {
        self.schema.columns()
    }

    fn supports_batched_consumption(&self) -> bool {
        // Plain scans keep predicate evaluation in row order. Candidate materialization, generated fields and locking/recheck reads retain their row boundaries.
        matches!(self.input, ScoredInputCursor::All { .. })
            && self.lock_origin.is_none()
            && !self.recheck_pinned
            && !self.requires_materialization()
    }

    fn physical_schema(&self) -> Option<&crate::RowSchema> {
        Some(&self.schema)
    }

    fn output_ordering(&self) -> &[crate::PhysicalOrder] {
        &self.ordering
    }

    fn next_row(&mut self) -> ExecResult<Option<ResultRow>> {
        Ok(self.next_batch(1)?.into_iter().next())
    }

    fn next_batch(&mut self, max_rows: usize) -> ExecResult<Vec<ResultRow>> {
        loop {
            let entries = self.next_entries(max_rows)?;
            if entries.is_empty() {
                return Ok(Vec::new());
            }
            let reached_end = entries.len() < max_rows;
            let rows = self.materialize_entries(&entries)?;
            if !rows.is_empty() || reached_end {
                return Ok(rows);
            }
        }
    }

    fn next_physical_batch(&mut self, max_rows: usize) -> ExecResult<Vec<crate::PhysicalRow>> {
        Ok(self.pull_physical_rows(max_rows)?.into_rows())
    }

    fn collect_spill(
        &mut self,
        buffer: &mut crate::SpillBuffer,
        schema: &crate::RowSchema,
    ) -> ExecResult<bool> {
        loop {
            let rows = self.pull_physical_rows(crate::DEFAULT_BATCH_SIZE)?;
            if rows.is_empty() {
                return Ok(true);
            }
            rows.push_to(buffer, schema)?;
        }
    }

    fn collect_materialized(
        &mut self,
        sink: &mut crate::query::output::MaterializedResultSink<'_>,
    ) -> ExecResult<bool> {
        self.collect_shared_public_rows(sink)
    }

    fn consume_into_aggregate(
        &mut self,
        executor: &mut dyn crate::AggregateExecutor,
    ) -> ExecResult<bool> {
        if self.appended_doc_id_attribute.is_some() || self.appended_score_attribute.is_some() {
            return Ok(false);
        }
        if !executor.supports_projected_rows() {
            return Ok(false);
        }
        if matches!(self.input, ScoredInputCursor::All { after: None })
            && self.rows_are_interchangeable()
            && executor.accepts_cardinality()
        {
            let cancellation = self.index_read_control.cancellation();
            cancellation.check().map_err(SQLError::from)?;
            self.statistics.begin();
            self.serializable.observe_relation()?;
            let rows = self.table.visible_document_count()?;
            self.statistics.visited(rows);
            self.input = ScoredInputCursor::Entries(std::vec::IntoIter::default());
            cancellation.check().map_err(SQLError::from)?;
            executor.consume_cardinality(rows)?;
            return Ok(true);
        }
        let supports_storage_borrowed_rows = executor.supports_storage_borrowed_rows();
        loop {
            if supports_storage_borrowed_rows {
                if let Some(reached_end) =
                    self.aggregate_shared_batch(crate::batch::DEFAULT_BATCH_SIZE, executor)?
                {
                    if reached_end {
                        return Ok(true);
                    }
                    continue;
                }
            }
            let entries = self.next_entries(crate::batch::DEFAULT_BATCH_SIZE)?;
            if entries.is_empty() {
                return Ok(true);
            }
            let reached_end = entries.len() < crate::batch::DEFAULT_BATCH_SIZE;
            self.aggregate_entries(&entries, executor)?;
            if reached_end {
                return Ok(true);
            }
        }
    }
}

#[cfg(test)]
mod tests;
