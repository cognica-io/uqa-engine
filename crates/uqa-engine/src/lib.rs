//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Top-level engine: a per-table [`DocumentStore`] + [`InvertedIndex`]
//! pair, document mutation entry points, and a minimal `search` API for
//! text-only round trips. Backed either by in-memory stores
//! ([`Engine::new`]), the `SQLite`/`SQLCipher` constructors, or a swappable
//! [`uqa_storage::PersistentStorageProvider`]; the operator pipeline is
//! identical across backends.
//!
//! # Public API surface
//!
//! Construction:
//! - [`Engine::new`] - purely in-memory; great for tests and the REPL.
//! - [`Engine::open`] - `SQLite`-backed catalog at the given path; reopens
//!   restore tables, models, and graphs from disk.
//! - [`Engine::open_encrypted`] - same catalog restore path, with a
//!   `SQLCipher` key applied before any schema access.
//! - [`Engine::open_compressed`] - schema-neutral compressed `SQLite` VFS.
//! - [`Engine::open_compressed_encrypted`] - compressed chunks encrypted
//!   after compression.
//! - [`Engine::from_persistent_provider`] - storage-neutral construction for
//!   redb and application-defined providers, with backend-neutral sessions.
//!
//! Schema and table lifecycle:
//! - [`Engine::create_table`] - register a table with declared columns.
//! - [`Engine::create_default_table`] - convenience for FTS-only tables.
//! - [`Engine::create_vector_field`] - attach a vector field to an
//!   existing table.
//!
//! Document mutation:
//! - [`Engine::add_document`], [`Engine::add_document_with_vectors`]
//! - [`Engine::add_vector`] - set or replace a vector for an existing doc.
//! - [`Engine::get_document`], [`Engine::delete_document`]
//! - [`Engine::document_count`]
//! - [`Engine::transaction`], [`Engine::sql_batch`] - group writes under one
//!   engine transaction.
//!
//! Querying:
//! - `Engine::sql` (defined in [`sql`]) - full SQL surface (select /
//!   insert / update / delete / create-table, plus the registered
//!   functions: `text_match`, `knn_match`, `fuse_bayesian_evidence` (plus
//!   exact alias `fuse_log_odds`), `pool_positive_evidence`,
//!   `multi_field_match`, `staged_retrieval`, `graph_*`, `deep_predict`).
//! - [`Engine::sql_cursor`] / [`Engine::sql_columnar`] - bounded, schema-ordered
//!   column batches for result sets that should not be retained in memory.
//! - [`Engine::poll_sql_notifications`], [`Engine::wait_for_sql_notifications`],
//!   and [`Engine::take_sql_notifications`] - receive committed
//!   `LISTEN`/`NOTIFY` messages for the current session.
//! - [`Engine::search`] - direct text-only retrieval returning a posting
//!   list.
//! - [`Engine::knn_search`], [`Engine::vector_similarity_search`] - k-NN
//!   over a vector field.
//! - [`Engine::hybrid_search`] - exact signed single-prior fusion of text and
//!   vector posting lists (no SQL parsing in the hot path).
//! - [`Engine::robust_hybrid_search`] - explicitly requested gated,
//!   confidence-scaled positive-evidence pooling.
//!
//! Deep-model persistence:
//! - [`Engine::save_model`], [`Engine::load_model`], [`Engine::drop_model`]
//! - [`Engine::deep_predict`] - runs a stored model against the cached
//!   feature row and returns ranked `(doc_id, score)` pairs.
//!
//! Graph workspaces (used by the Cypher front-end and the `graph_*`
//! SQL functions):
//! - [`Engine::create_graph`], [`Engine::drop_graph`]
//! - [`Engine::graph_with`] - read-only access by name.
//! - [`Engine::graph_with_mut`] - exclusive mutable access.
//!
//! Result types ([`SQLResult`], [`SQLParam`]) are re-exported from
//! `uqa-sql`. Errors flow through [`EngineError`], which wraps SQL and
//! storage errors so callers only need to match one enum.

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub mod backup;
pub mod functions;
pub mod migration;
pub mod operator_tree_bridge;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use uqa_storage::test_support as storage_test_support;
mod queries;
/// SQL result formatting, type metadata and bounded cursors.
pub use uqa_execution::result as sql;
pub use uqa_execution::statement::batch::ClientQueryReceiver;

mod analyzers;
mod async_sql_engine;
mod cancellation;
mod capabilities;
mod catalog_indexes;
mod domains;
mod fdw;
mod fts;
mod generated;
mod graphs;
mod hierarchy;
mod hook;
mod models;
mod notifications;
mod open;
pub use open::{ClientLogin, ClientLoginError, ClientSessionSource, DatabaseStartup};
pub mod extensions;
mod parameters;
mod prepared;
pub use prepared::{PreparedStatement, PreparedStatementDescription};
mod relations;
mod roles;
mod schema_security;
mod search;
mod sequence_catalog;
mod sequence_session;
mod sequence_snapshot;
mod sequences;
mod session;
mod wal_activity;
pub use uqa_core::replication_slot::SlotName;
pub use uqa_execution::catalog::activity::wal::{
    WALReceiverProgress, WALReceiverSource, WALReceiverState, WALSenderProgress, WALSenderState,
    WALSyncPriority, WALSyncState,
};
pub use wal_activity::{WALReceiver, WALSender};
mod sql_registry;
mod state;
pub use state::EpochSnapshot;
mod statistics;
pub use statistics::AutomaticStatisticsStatus;
pub use uqa_execution::maintenance::diskann::{
    DiskANNMaintenanceCensus, DiskANNMaintenancePhase, DiskANNMaintenanceStatus,
    DiskANNRebuildPolicy,
};
mod row_locks;
mod statement_cache;
mod table_storage;
mod tables;
mod transactions;
pub use transactions::{ExecutionCompletion, ExecutionOutcome};
mod user_functions;
mod value_index;

pub(crate) use uqa_execution::mutation::{
    deferred::DeferredConstraintCheck, overlay::CommandMutationOverlay,
};
pub(crate) use uqa_execution::row_locks::publication::TransactionRowChange;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use uqa_core::memory::RetainedValue;

use uqa_analysis::{analyzer::standard_analyzer, registry as analyzer_registry, Analyzer};
use uqa_core::{DocId, FieldName, Value};
use uqa_ml::{DeepLearnOutput, DeepModel, LearnOptions, TrainingSet};
use uqa_operators::ExecutionContext;
use uqa_scoring::{
    BM25Params, BayesianBM25Params, CalibrationMetrics, CalibrationReport, ParameterLearner,
    UnsupervisedBm25ScoreEstimator,
};
use uqa_sql::SQLError;
use uqa_storage::{
    document_store::Document, AnalyzerPhase, CatalogFacade, CatalogIndexRow, ColumnStatsInput,
    DocumentStore, HNSWIndex, HNSWIndexParams, IVFIndex, IVFIndexParams, InvertedIndex,
    MemoryDocumentStore, MemoryInvertedIndex, MemoryVectorIndex, PersistentStorageBackend,
    PersistentStorageProvider, PersistentStorageSession, RelationIdentity, StorageBackendError,
    StorageBackendResult, StorageSavepointId, TableSchema, VectorFieldSchema, VectorIndex,
    VectorIndexOpenMode, VectorIndexSpec,
};
use uqa_storage_sqlite::{
    ManagedConnection, SQLiteCompressedContainerAnchor, SQLiteStorageProvider,
};

pub use notifications::{
    NotificationReceive, NotificationSubscription, NotificationSubscriptionError,
    NotificationSubscriptionOptions, NotificationSubscriptionPermit, NotificationWait,
    SQLNotification, SQLNotificationOptions,
};
pub use sql::{SQLCursor, SQLCursorSummary};
pub use uqa_execution::catalog::security_labels::SecurityLabelCheck;
pub use uqa_execution::{ColumnVector, ColumnarBatch};
pub use uqa_sql::{
    ast::{SequenceBound, SequenceDataType, SequenceRestart},
    AsyncSQLEngine, NoticeLevel, SQLBatchError, SQLNotice, SQLParam, SQLResult,
};
pub use uqa_storage_sqlite::{DatabaseFileFormat, SQLiteCompressionOptions, SQLiteError};

use functions::RegisteredSQLFunction;
pub use functions::{
    SQLAggregateFactory, SQLAggregateFunction, SQLAggregateState, SQLFunctionContext,
    SQLFunctionOptions, SQLFunctionVolatility, SQLRowSource, SQLRowStream, SQLScalarFunction,
    SQLTableFunction, SQLTableFunctionResult, SQLTableFunctionStream,
};
use notifications::{
    NotificationHubOwner as NotificationHub, PendingListenAction, PendingNotification,
};
pub use sql_registry::{SQLFunctionRegistration, SQLFunctionRegistrationError};
use state::{
    DurableCatalogSnapshot, DurableCatalogState, EpochCoordinator, QueryRuntime, RuntimeExtensions,
    SessionContext, StorageContext, StoredView, StoredViewKind,
};
use statement_cache::{PreparedStatementPlan, SQLStatementCache};
pub use uqa_sql::catalog::server_configuration::{
    ServerConfiguration, ServerConfigurationFiles, ServerInstallation,
};

#[cfg(test)]
use uqa_execution::catalog::sequence::restoration::SEQUENCES_METADATA_KEY;
/// Default nesting cap for user-defined function calls. Exceeding it
/// raises `stack depth limit exceeded`, mirroring the `PostgreSQL`
/// `max_stack_depth` guard.
const SQL_FUNCTION_DEPTH_LIMIT: usize = 128;

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("SQL error: {0}")]
    SQL(#[from] SQLError),
    #[error("storage error: {0}")]
    Storage(#[from] SQLiteError),
}

pub type EngineResult<T> = std::result::Result<T, EngineError>;

pub use uqa_core::ScoredEntry;

pub use uqa_scoring::{TextSearchAlgorithm, TextSearchProfile};

pub use table_storage::VectorFieldSpec;
pub use uqa_storage::FtsIndexStat;

pub use uqa_scoring::ScoringMode;

type TableFieldAnalyzerRegistry = uqa_storage::analyzer_binding::registry::FieldAnalyzerCatalog;
type SessionPortalTableSnapshots = Arc<session::RetainedStatementTables>;
type SessionPortalViewSnapshots = RetainedValue<uqa_sql::catalog::stored_view::ViewDefinitions>;
type SessionPortalSQLFunctionSnapshots =
    RetainedValue<uqa_sql::routines::registry::RoutineRegistry>;
type SessionPortalCatalogSnapshot = Arc<session::RetainedCatalogSnapshot>;
type SessionPortalTransactionOverlay =
    Arc<BTreeMap<String, uqa_execution::query::document_changes::DocumentChanges>>;
type FixedTransactionCatalogBaseline = BTreeMap<[u8; 16], (RelationIdentity, Vec<u8>)>;
type NontransactionalSequenceValues =
    uqa_execution::catalog::sequence::session::NontransactionalSequenceValues;
type NontransactionalSequenceSource = Arc<
    uqa_storage::memory_capture::MemoryCaptureCell<
        uqa_execution::catalog::sequence::capture::SequenceCaptureSource,
    >,
>;

/// Unified query engine composed from explicit storage, durable-catalog,
/// session, extension, epoch, and query-runtime ownership domains.
pub struct Engine {
    storage: StorageContext,
    durable: Arc<DurableCatalogState>,
    session: Arc<SessionContext>,
    extensions: RuntimeExtensions,
    epochs: Arc<EpochCoordinator>,
    runtime: QueryRuntime,
    row_locks: Arc<row_locks::RowLockManager>,
    statistics: Arc<statistics::StatisticsCoordinator>,
    notification_hub: Arc<NotificationHub>,
    session_id: u64,
    owns_session_registration: bool,
    query_table_snapshots: Option<SessionPortalTableSnapshots>,
    query_view_snapshots: Option<SessionPortalViewSnapshots>,
    query_sql_function_snapshots: Option<SessionPortalSQLFunctionSnapshots>,
    query_catalog_snapshot: Option<SessionPortalCatalogSnapshot>,
    query_transaction_overlay: Option<SessionPortalTransactionOverlay>,
    query_transaction_origin: Option<u64>,
}

pub use uqa_execution::catalog::activity::{
    ClientConnection, ClientPeer, GSSAPIConnection, SSLConnection,
};

pub use uqa_execution::catalog::sequence::SequenceState;
pub use uqa_execution::catalog::subscriptions::{
    PublisherOperation, SubscriptionPublisher, SubscriptionTables,
};
pub use uqa_execution::cumulative::replication_slots::ReplicationSlotActivity;
pub use uqa_execution::cumulative::subscriptions::{
    SubscriptionConflict, SubscriptionEvent, SubscriptionProgress, SubscriptionWorkerKind,
};
pub use uqa_sql::catalog::subscriptions::TableSyncProgress;

/// A logical replication worker registered for this session's backend PID.
/// Dropping the handle unregisters the worker and any dependent parallel workers.
pub struct SubscriptionWorker<'a> {
    engine: &'a Engine,
    lease: uqa_execution::cumulative::subscriptions::WorkerLease<'a>,
}

impl SubscriptionWorker<'_> {
    /// Publish the current receive and reply positions and message times.
    pub fn progress(&self, progress: SubscriptionProgress) -> Result<(), SQLError> {
        self.lease.progress(progress)
    }

    /// Report a conflict from any worker or a terminal error for this worker's kind.
    /// A recorded terminal error retires the worker even on rollback. With
    /// `disable_on_error`, disabling the subscription takes effect on commit.
    /// Check both the report result and the outcome of any enclosing transaction.
    pub fn report(&self, event: SubscriptionEvent) -> Result<(), SQLError> {
        self.engine.with_implicit_definition_transaction(|engine| {
            engine
                .subscription_context()
                .report_event(&self.lease, event)
        })
    }
}

impl Engine {
    /// Attribute a decoder batch or completed transaction to a logical replication slot.
    pub fn report_replication_slot_activity(
        &self,
        name: &str,
        event: ReplicationSlotActivity,
    ) -> Result<(), SQLError> {
        self.with_implicit_definition_transaction(|engine| {
            uqa_execution::catalog::replication_slots::report_activity(
                &engine.catalog_execution(),
                name,
                event,
            )
        })
    }

    /// Register a worker for an enabled subscription owned by the current role.
    pub fn start_subscription_worker(
        &self,
        subscription: std::num::NonZeroU32,
        kind: SubscriptionWorkerKind,
    ) -> Result<SubscriptionWorker<'_>, SQLError> {
        let lease = self.with_implicit_definition_transaction(|engine| {
            engine.subscription_context().start_worker(
                &self.statistics.cumulative,
                subscription,
                self.backend_process_id(),
                kind,
            )
        })?;
        Ok(SubscriptionWorker {
            engine: self,
            lease,
        })
    }
}

impl Engine {
    /// Select the publisher for subscription commands in sessions sharing this engine.
    /// Only local configuration changes are possible without a publisher.
    /// The callback can read credentials and must be trusted by the host.
    pub fn set_subscription_publisher(&self, publisher: Option<Arc<dyn SubscriptionPublisher>>) {
        *self.extensions.subscription_publisher.write() = publisher;
    }
}

#[derive(Clone, Copy, Default)]
struct TransactionDirtyState {
    table_data: bool,
    table_catalog: bool,
    catalog_registry: bool,
}

/// Physical write admission for the lifetime of a transaction. Savepoint undo restores SQL access characteristics but cannot turn an already promoted physical writer back into an unwritten reader.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TransactionIntent {
    ReadOnly,
    ReadWrite,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BackendTransactionMode {
    Deferred,
    Writer,
    Versioned,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransactionStatus {
    Active,
    Failed,
    FailedBackendAborted { data_restored: bool },
    CommitPending(uqa_storage::mvcc::TransactionOutcomeId),
    RollbackPending(uqa_storage::mvcc::TransactionOutcomeId),
}

impl TransactionStatus {
    fn failed(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::FailedBackendAborted { .. } | Self::RollbackPending(_)
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransactionFrameKind {
    ExplicitBlock,
    SQLBatch,
    ImplicitStatement,
    ImplicitOperation,
    SimpleQuery,
}
impl TransactionFrameKind {
    fn is_implicit(self) -> bool {
        matches!(self, Self::ImplicitStatement | Self::ImplicitOperation)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TransactionCharacteristicsState {
    isolation: uqa_sql::ast::TransactionIsolationLevel,
    read_only: bool,
    deferrable: bool,
    /// The characteristics the transaction assigned itself with `BEGIN`, `SET TRANSACTION` or `SET transaction_*`, which `pg_settings` reports with the source `session` rather than `override`.
    assigned: u8,
}

impl TransactionCharacteristicsState {
    const ISOLATION_ASSIGNED: u8 = 1;
    const READ_ONLY_ASSIGNED: u8 = 2;
    const DEFERRABLE_ASSIGNED: u8 = 4;
}

impl Default for TransactionCharacteristicsState {
    fn default() -> Self {
        Self {
            isolation: uqa_sql::ast::TransactionIsolationLevel::ReadCommitted,
            read_only: false,
            deferrable: false,
            assigned: 0,
        }
    }
}

pub(crate) use uqa_sql::catalog::constraints::ConstraintIdentity;

#[derive(Debug, Clone, Default)]
pub(crate) struct ConstraintModeState {
    all: Option<bool>,
    named: BTreeMap<ConstraintIdentity, bool>,
}

struct TransactionFrame {
    started_at_micros: i64,
    /// A simple query owns an atomic frame. BEGIN promotes it to an explicit block.
    kind: TransactionFrameKind,
    storage_savepoint: Option<StorageSavepointId>,
    intent: TransactionIntent,
    backend_mode: BackendTransactionMode,
    status: TransactionStatus,
    characteristics: TransactionCharacteristicsState,
    first_snapshot_set: bool,
    /// Temporary object access survives subtransaction abort.
    temporary_access: bool,
    fixed_snapshot: Option<FixedTransactionSnapshot>,
    fixed_catalog_records: Option<Arc<uqa_storage::mvcc::CommittedReadBoundary>>,
    /// Last committed table catalog installed while a fixed row snapshot is active. Immutable fingerprints distinguish this transaction's own DDL overlay from definitions refreshed from sibling commits.
    fixed_catalog_baseline: Option<FixedTransactionCatalogBaseline>,
    /// `PostgreSQL` transaction/subtransaction IDs along the active frame path. The first slot belongs to this frame and each following slot to the correspondingly indexed SQL savepoint.
    xid_levels: Vec<Option<row_locks::TransactionLock>>,
    /// The outer transaction's tuple command sequence, shared across all of its savepoints.
    tuple_commands: Option<Arc<uqa_execution::query::scope::TransactionCommandCounter>>,
    /// The outer frame owns the virtual transaction until completion or top-level abort.
    virtual_transaction: Option<Arc<row_locks::VirtualTransaction>>,
    savepoints: Vec<TransactionSavepoint>,
    session_snapshot: SessionStateSnapshot,
    data_snapshot: transactions::FrameDataSnapshot,
    dirty_at_begin: TransactionDirtyState,
    prepared_changes: uqa_execution::statement::prepared::invalidation::PreparedInvalidationLog,
    /// Lock mark this frame started with. Rolling the whole frame back releases every acquisition at or above it, independent of the savepoint marks the frame allocated later.
    begin_lock_mark: u32,
    lock_mark: u32,
    next_lock_mark: u32,
    snapshot_baseline: row_locks::TransactionSnapshotBaseline,
    row_changes: Vec<TransactionRowChange>,
    /// The index of the rows the transaction changed, which reads at a fixed snapshot take views of; only the outer frame keeps one.
    fixed_identities: Option<uqa_execution::query::document_changes::ChangedIdentities>,
    statistics_changes: statistics::StatisticsChanges,
    analyzed_heaps: statistics::AnalyzedHeaps,
    relation_writes: uqa_execution::cumulative::relations::RelationWrites,
    /// A committed maintenance transition needs the database worker.
    schedule_statistics: bool,
    /// A standalone, single-table automatic analysis can describe its entire commit.
    statistics_target: Option<Box<uqa_execution::maintenance::analyze::AnalyzeTarget>>,
    deferred_constraint_checks: Vec<DeferredConstraintCheck>,
    deferred_constraint_trigger_events:
        Vec<uqa_execution::mutation::triggers::DeferredConstraintTriggerEvent>,
    pending_listen_actions: Vec<PendingListenAction>,
    pending_notifications: Vec<PendingNotification>,
    pending_notification_commit:
        parking_lot::Mutex<Option<Box<notifications::CrossNotificationCommit>>>,
    constraint_modes: ConstraintModeState,
    /// Values allocated by `nextval` or installed by `setval` are not rolled back in `PostgreSQL`, except that allocations made against a transactionally changed sequence definition roll back with that definition. Every active frame records values by definition generation so transaction, savepoint, and PL/pgSQL exception rollback can reapply exactly the generation owned by the rollback target while preserving the latest session `currval` and `lastval` effects.
    nontransactional_sequence_values: NontransactionalSequenceSource,
}

enum FixedTransactionSnapshot {
    Pinned(Arc<Engine>),
    Detached(Arc<crate::state::TableRegistryMap>),
}

impl FixedTransactionSnapshot {
    fn table(&self, relation: &RelationIdentity) -> Option<Arc<TableState>> {
        match self {
            Self::Pinned(snapshot) => snapshot.storage.tables.read().get(relation).cloned(),
            Self::Detached(tables) => tables.get(relation).cloned(),
        }
    }

    fn table_for_live_relation(
        &self,
        relation: &RelationIdentity,
        live: &TableState,
    ) -> Option<Arc<TableState>> {
        let row_generation = live.row_generation();
        let exact = self.table(relation);
        if exact
            .as_ref()
            .is_some_and(|table| table.row_generation() == row_generation)
        {
            return exact;
        }
        match self {
            Self::Pinned(snapshot) => snapshot
                .storage
                .tables
                .read()
                .values()
                .find(|table| table.row_generation() == row_generation)
                .cloned(),
            Self::Detached(tables) => tables
                .values()
                .find(|table| table.row_generation() == row_generation)
                .cloned(),
        }
    }
}

struct TransactionSavepoint {
    name: String,
    storage_savepoint: StorageSavepointId,
    characteristics: TransactionCharacteristicsState,
    session_snapshot: SessionStateSnapshot,
    data_snapshot: Option<std::sync::Arc<EngineDataSnapshot>>,
    dirty: TransactionDirtyState,
    prepared_change_mark:
        uqa_execution::statement::prepared::invalidation::PreparedInvalidationMark,
    lock_mark: u32,
    /// The length of the frame's row changes at the savepoint. The changes only grow after it, so a rollback truncates them to this length.
    row_changes: usize,
    statistics_changes: statistics::StatisticsChanges,
    relation_writes: uqa_execution::cumulative::relations::RelationWrites,
    deferred_constraint_checks: Vec<DeferredConstraintCheck>,
    deferred_constraint_trigger_events:
        Vec<uqa_execution::mutation::triggers::DeferredConstraintTriggerEvent>,
    pending_listen_actions: Vec<PendingListenAction>,
    pending_notifications: Vec<PendingNotification>,
    constraint_modes: ConstraintModeState,
}

#[derive(Default)]
struct SessionState {
    values: SessionValues,
    sql_statement_cache: SQLStatementCache,
}

impl std::ops::Deref for SessionState {
    type Target = SessionValues;
    fn deref(&self) -> &SessionValues {
        &self.values
    }
}

impl std::ops::DerefMut for SessionState {
    fn deref_mut(&mut self) -> &mut SessionValues {
        &mut self.values
    }
}

/// Session values restored on transaction and savepoint rollback across storage providers.
#[derive(Clone, Default)]
struct SessionValues {
    /// A pinned physical graph view plus this transaction's changed identities. Savepoints retain only handles and changed-id checkpoints, never graph payload replicas.
    graph_overlay: Option<GraphTransactionOverlay>,
    search_path: Arc<Vec<String>>,
    /// The OIDs of the session's temporary namespace and its TOAST namespace once its first temporary object created them; a rollback past that creation forgets them.
    temporary_namespace: Option<uqa_sql::catalog::temporary_namespace::TemporaryNamespaceOids>,
    session_vars: BTreeMap<String, String>,
    parameter_scopes: uqa_sql::semantics::parameters::ParameterScopes<state::RuntimeParameterValue>,
    sequence_currvals: BTreeMap<RelationIdentity, SessionSequenceValue>,
    last_sequence: Option<SessionLastSequenceReference>,
    sequence_discard_generation: u64,
    listened_channels: Vec<String>,
    authorization: uqa_sql::catalog::roles::session::SessionAuthorization,
}

#[derive(Clone, Default)]
struct SessionStateSnapshot {
    catalog: Option<transactions::RollbackCatalog>,
    values: SessionValues,
    large_object_descriptor_mark: u64,
    statement_cache: statement_cache::StatementCacheCheckpoint,
    command_overlays: Vec<uqa_execution::mutation::overlay::CommandOverlayCheckpoint>,
    /// Rollback removes portals opened after the boundary without rewinding or resurrecting earlier portals.
    portal_names: BTreeSet<String>,
}

#[derive(Clone)]
struct GraphTransactionOverlay {
    store: Arc<uqa_graph::PersistentGraphStore>,
    names: Arc<BTreeSet<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PinnedPortalTransactionControl {
    MakeHoldable,
    Reject,
}

struct SessionPortalState {
    data: SessionPortalData,
    snapshot: Option<Arc<row_locks::RegisteredTransactionSnapshot>>,
    schema: uqa_sql::RowSchema,
    transaction_origin: u64,
    position: SessionPortalPosition,
    scrollable: bool,
    holdable: bool,
    /// Action to take when procedural transaction control encounters this pinned PL/pgSQL loop portal.
    pinned_transaction_control: PinnedPortalTransactionControl,
    /// A PL/pgSQL row loop pins its portal while user statements run so the loop body cannot close the executor that owns its current tuple batch.
    pin_count: usize,
    /// Retain live catalog visibility while the executor is temporarily outside the session map.
    registration: uqa_execution::statement::portal::PortalRegistration,
}

use uqa_execution::statement::portal::{SessionPortalCommandDeclaration, SessionPortalDeclaration};

enum SessionPortalData {
    Pending {
        query: Arc<uqa_execution::statement::portal::PortalQuery>,
        table_snapshots: SessionPortalTableSnapshots,
        view_snapshots: SessionPortalViewSnapshots,
        sql_function_snapshots: SessionPortalSQLFunctionSnapshots,
        catalog_snapshot: SessionPortalCatalogSnapshot,
        restart: Option<SessionPortalRestart>,
    },
    PendingCommand {
        command: Box<uqa_planner::CommandPlan>,
        params: Vec<SQLParam>,
        /// Preserve `PostgreSQL` 18's explicit-`SCROLL` DML tuple image while retaining the command's returned row count.
        null_returning_values: bool,
    },
    Result(SQLResult),
    Indexed(SessionPortalMaterialization),
    Streaming {
        worker: SessionPortalWorker,
        materialized: Option<SessionPortalMaterialization>,
        /// Number consumed from the forward-only worker, including rows discarded by MOVE.
        forward_rows: usize,
        eof: bool,
        restart: Option<SessionPortalRestart>,
    },
}

struct SessionPortalRestart {
    query: Arc<uqa_execution::statement::portal::PortalQuery>,
    table_snapshots: SessionPortalTableSnapshots,
    view_snapshots: SessionPortalViewSnapshots,
    sql_function_snapshots: SessionPortalSQLFunctionSnapshots,
    catalog_snapshot: SessionPortalCatalogSnapshot,
}

struct SessionPortalMaterialization {
    /// Rows already consumed before a forward-only cursor became holdable.
    preceding: usize,
    rows: uqa_execution::IndexedSpill,
}

use uqa_execution::statement::portal::worker::{
    ResumableQueryRequest as SessionPortalWorkerRequest, ResumableQueryResponse,
    ResumableQueryWorker,
};
type SessionPortalWorker = ResumableQueryWorker<Vec<Value>>;
type SessionPortalWorkerResponse = ResumableQueryResponse<Vec<Value>>;

/// `PostgreSQL` distinguishes the positions before the first row and after the last row from a position on a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionPortalPosition {
    BeforeFirst,
    /// The one-based position of the current row.
    OnRow(usize),
    /// Number of rows processed while moving forward before the executor reported end of scan.
    AfterLast(usize),
}

#[derive(Clone, Copy)]
struct SessionRandomState {
    s0: u64,
    s1: u64,
}

impl Default for SessionRandomState {
    fn default() -> Self {
        Self {
            s0: 0x5851_f42d_4c95_7f2d,
            s1: 0x1405_7b7e_f767_814f,
        }
    }
}

struct EngineDataSnapshot {
    /// Undo alone retains mutable owners needed to restore dropped/replaced tables.
    table_owners: BTreeMap<RelationIdentity, Arc<TableState>>,
    data: Arc<EngineSnapshotData>,
    foreign_memory_tables: BTreeMap<RelationIdentity, Vec<uqa_sql::ResultRow>>,
}

/// Immutable transaction values can outlive undo without pinning later mutable table contents. This is an internal source generation, not an admitted or temporary-filtered backup image.
struct EngineSnapshotData {
    tables: BTreeMap<RelationIdentity, TableDataSnapshot>,
    memory_membership: Option<state::MembershipSnapshot>,
    sources: Option<state::SnapshotSources>,
    private_graphs: Option<state::MemoryGraphCatalog>,
    durable: DurableCatalogSnapshot,
}

struct TableDataSnapshot {
    object_id: [u8; 16],
    catalog_oids: Option<uqa_sql::catalog::relation_oids::RelationCatalogOids>,
    persistence: uqa_sql::ast::RelationPersistence,
    on_commit: uqa_sql::ast::OnCommitAction,
    security: state::CatalogSnapshot<
        uqa_sql::catalog::table_metadata::TableMetadata<state::BoundTableSecurity>,
        uqa_sql::catalog::security::table_binding::CapturedTableSecurity,
    >,
    storage_generation: state::CatalogSnapshot<state::TableGeneration>,
    document_store: uqa_storage::memory_capture::MemoryCaptureCell<
        uqa_storage::StorageHandle<dyn DocumentStore>,
    >,
    inverted_index: uqa_storage::memory_capture::MemoryCaptureCell<
        uqa_storage::StorageHandle<dyn InvertedIndex>,
    >,
    vector_indexes:
        uqa_storage::memory_capture::MemoryCaptureCell<uqa_storage::vector_index::VectorIndexes>,
    value_indexes: uqa_storage::memory_capture::MemoryCaptureCell<
        uqa_execution::catalog::index::value::ValueIndexes,
    >,
    fts_fields:
        state::CatalogSnapshot<uqa_sql::catalog::table_metadata::TableMetadata<Vec<FieldName>>>,
    columns: state::CatalogSnapshot<
        uqa_sql::catalog::table_definition::TableDefinition<Vec<uqa_sql::ast::ColumnDef>>,
    >,
    columns_declared: state::CatalogSnapshot<bool>,
    /// One-past-the-last allocated document id. `u128` is intentional: it
    /// represents `u64::MAX + 1`, so exhaustion is distinguishable from an
    /// available final id and can never wrap or issue a duplicate.
    next_id: state::CatalogSnapshot<u128>,
    /// Undo restores rows. A committed backup selects physical versions at its own cut.
    tuple_versions: Option<
        uqa_storage::memory_capture::MemoryCaptureKey<uqa_storage::mvcc::CapturedTupleVersions>,
    >,
    heap_retirements: state::CatalogSnapshot<
        uqa_storage::mvcc::HeapRetirements,
        uqa_storage::mvcc::CapturedHeapRetirements,
    >,
    maps_integer_keys: state::CatalogSnapshot<bool>,
    analyzer: state::CatalogSnapshot<
        uqa_analysis::AnalyzerDefinition,
        uqa_analysis::AnalyzerConfigurationImage,
    >,
    column_stats: state::CatalogSnapshot<uqa_planner::ColumnStatistics>,
    column_stats_loaded: state::CatalogSnapshot<bool>,
    column_stats_dirty: state::CatalogSnapshot<bool>,
    statistics_maintenance: state::CatalogSnapshot<statistics::MaintenanceState>,
    table_checks: state::CatalogSnapshot<
        uqa_sql::catalog::table_definition::TableDefinition<Vec<uqa_sql::ast::TableCheck>>,
    >,
    row_security: state::CatalogSnapshot<
        uqa_sql::catalog::table_definition::TableDefinition<
            uqa_sql::catalog::row_security::TableRowSecurity,
        >,
    >,
    storage_options: state::CatalogSnapshot<
        uqa_sql::catalog::table_metadata::TableMetadata<
            uqa_sql::schema::relation_options::TableOptions,
        >,
    >,
    foreign_keys: state::CatalogSnapshot<
        uqa_sql::catalog::table_metadata::TableMetadata<Vec<uqa_sql::ast::ForeignKey>>,
    >,
    key_constraints: state::CatalogSnapshot<
        uqa_sql::catalog::table_metadata::TableMetadata<Vec<uqa_sql::ast::TableKeyConstraint>>,
    >,
    hierarchy: state::CatalogSnapshot<
        uqa_sql::catalog::table_definition::TableDefinition<uqa_sql::ast::TableHierarchy>,
    >,
    row_type_array_name:
        state::CatalogSnapshot<uqa_sql::catalog::table_metadata::TableMetadata<Option<String>>>,
    dropped_attributes: state::CatalogSnapshot<
        uqa_sql::catalog::table_metadata::TableMetadata<
            Vec<uqa_sql::catalog::relation_attributes::DroppedAttribute>,
        >,
    >,
    doc_count_cache: u64,
    doc_count_dirty: bool,
}

pub(crate) struct TableState {
    /// Session-local relation generation. Reloads of the same catalog object preserve this value, while CREATE allocates a new value even when a dropped relation's name is reused.
    lifecycle_id: std::sync::atomic::AtomicU64,
    /// Durable logical relation identity used by `PostgreSQL` catalogs. Renames, schema changes, `TRUNCATE`, and reopen preserve it.
    object_id: [u8; 16],
    /// Durable SQL role ownership and ACL. Mutations publish this value atomically and preserve the relation's logical and physical identities.
    security: state::TableMetadataCell<
        state::BoundTableSecurity,
        uqa_sql::catalog::security::table_binding::CapturedTableSecurity,
    >,
    /// The tuple address space and the row lifetime used by fixed snapshots change together on truncation. A rewrite changes only the address space.
    storage_generation: state::CatalogCell<state::TableGeneration>,
    pub(crate) document_store: uqa_storage::memory_capture::MemoryCaptureCell<
        uqa_storage::StorageHandle<dyn DocumentStore>,
    >,
    inverted_index: uqa_storage::memory_capture::MemoryCaptureCell<
        uqa_storage::StorageHandle<dyn InvertedIndex>,
    >,
    vector_indexes:
        uqa_storage::memory_capture::MemoryCaptureCell<uqa_storage::vector_index::VectorIndexes>,
    fts_fields: state::TableMetadataCell<Vec<FieldName>>,
    /// Column schema captured at CREATE TABLE / ALTER TABLE time, driving auto-id allocation and ALTER COLUMN bookkeeping.
    columns: state::TableDefinitionCell<Vec<uqa_sql::ast::ColumnDef>>,
    columns_declared: state::CatalogCell<bool>,
    /// Retained document-ID floor. Capable persistent backends reserve from the storage-owned durable namespace; temporary, memory and serialized backends use this local state. `u128` preserves the exhausted `u64::MAX + 1` value.
    next_id: state::CatalogCell<u128>,
    /// Old heap slots retired by the transactions owning the document changes.
    heap_retirements: state::CatalogCell<
        uqa_storage::mvcc::HeapRetirements,
        uqa_storage::mvcc::CapturedHeapRetirements,
    >,
    /// The current block of stored row versions in this table generation. Persistent sessions own disjoint blocks.
    tuple_versions: state::TableTupleVersions,
    /// Whether the table's single integer primary key, if it has one, names its rows' identities (see `MutationIdentifiers::maps_integer_keys`). A table an earlier version wrote with a row at an identity its key does not name resolves its keys through the key's index instead.
    maps_integer_keys: state::CatalogCell<bool>,
    analyzer: state::CatalogCell<
        uqa_analysis::AnalyzerDefinition,
        uqa_analysis::AnalyzerConfigurationImage,
    >,
    /// Per-column statistics refreshed by `ANALYZE table_name` or lazily
    /// by `column_stats` after writes mark the table dirty. Keyed by column
    /// name.
    column_stats: state::CatalogCell<uqa_planner::ColumnStatistics>,
    column_stats_loaded: state::CatalogCell<bool>,
    column_stats_dirty: state::CatalogCell<bool>,
    /// Changes since the last analysis of a table that no catalog tracks: tables of a memory-only engine and temporary tables. Their lazy analysis follows the maintenance policy of durable tables instead of re-analyzing after every write.
    statistics_maintenance: state::CatalogCell<statistics::MaintenanceState>,
    /// Table-level `CHECK` constraints, evaluated against every row
    /// at INSERT / UPDATE time.
    table_checks: state::TableDefinitionCell<Vec<uqa_sql::ast::TableCheck>>,
    row_security: state::TableDefinitionCell<uqa_sql::catalog::row_security::TableRowSecurity>,
    /// Table-level `FOREIGN KEY` constraints. Each entry binds local
    /// columns to a `(ref_table, ref_columns)` lookup target.
    storage_options: state::TableMetadataCell<uqa_sql::schema::relation_options::TableOptions>,
    foreign_keys: state::TableMetadataCell<Vec<uqa_sql::ast::ForeignKey>>,
    /// Typed PRIMARY KEY / UNIQUE tuples, including composite keys and
    /// their SQL NULL-equality policy.
    key_constraints: state::TableMetadataCell<Vec<uqa_sql::ast::TableKeyConstraint>>,
    /// Direct parents, an optional partition key, and an optional child bound.
    /// The complete object is persisted with the table's constraint envelope.
    hierarchy: state::TableDefinitionCell<uqa_sql::ast::TableHierarchy>,
    /// Lazily built per-column value indexes for PRIMARY KEY / UNIQUE
    /// / `CREATE INDEX` btree columns. Maintained incrementally by the
    /// document write paths; cleared on bulk reloads.
    value_indexes: uqa_storage::memory_capture::MemoryCaptureCell<
        uqa_execution::catalog::index::value::ValueIndexes,
    >,
    /// Cached `document_store.len()`. Persistent stores answer `len`
    /// with a `COUNT(*)` query, which used to run once per SQL
    /// statement for planner row estimates; the cache is invalidated
    /// by every write and recomputed on demand.
    doc_count_cache: std::sync::atomic::AtomicU64,
    doc_count_dirty: AtomicBool,
    /// Immutable relation lifecycle attributes captured at creation.
    persistence: uqa_sql::ast::RelationPersistence,
    on_commit: uqa_sql::ast::OnCommitAction,
    /// The public OIDs allocated when the table was created; `None` for a table created before OIDs were recorded, which derives them from its identity.
    catalog_oids: Option<uqa_sql::catalog::relation_oids::RelationCatalogOids>,
    row_type_array_name: state::TableMetadataCell<Option<String>>,
    dropped_attributes:
        state::TableMetadataCell<Vec<uqa_sql::catalog::relation_attributes::DroppedAttribute>>,
    /// The state header retires after its fields; independently shared generations keep their own admission after this table is dropped.
    _image_memory: Option<uqa_core::memory::MemoryReservation>,
}

impl TableState {
    fn lifecycle_id(&self) -> u64 {
        self.lifecycle_id.load(Ordering::Acquire)
    }

    fn storage_generation(&self) -> [u8; 16] {
        self.storage_generation.read().physical
    }

    fn row_generation(&self) -> [u8; 16] {
        self.storage_generation.read().rows
    }

    fn object_id(&self) -> [u8; 16] {
        self.object_id
    }

    fn recorded_catalog_oids(
        &self,
    ) -> Option<uqa_sql::catalog::relation_oids::RelationCatalogOids> {
        self.catalog_oids
    }

    /// The table's public OIDs: the recorded ones, or those its identity derives.
    fn relation_oids(&self) -> uqa_sql::catalog::relation_oids::RelationCatalogOids {
        self.catalog_oids.unwrap_or_else(|| {
            uqa_sql::catalog::relation_oids::RelationCatalogOids::legacy(
                uqa_sql::catalog::relation_oids::RelationOidKind::Table,
                &self.object_id,
            )
        })
    }

    /// The namespace this table's document identities are allocated and observed in.
    fn document_id_namespace(
        &self,
    ) -> uqa_storage::document_store::identifiers::DocumentIdNamespace {
        uqa_storage::document_store::identifiers::DocumentIdNamespace {
            object: self.object_id(),
            generation: self.storage_generation(),
        }
    }

    fn role_owner(&self) -> uqa_sql::catalog::roles::RoleIdentity {
        self.security.read().role_owner
    }

    fn security(&self) -> state::BoundTableSecurity {
        self.security.read().clone()
    }

    fn fts_fields(&self) -> Vec<FieldName> {
        self.fts_fields.read().clone()
    }
}

fn next_table_lifecycle_id() -> u64 {
    static NEXT_TABLE_LIFECYCLE_ID: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(1);
    uqa_core::atomic::try_update_u64(
        &NEXT_TABLE_LIFECYCLE_ID,
        Ordering::Relaxed,
        Ordering::Relaxed,
        |current| current.checked_add(1),
    )
    .expect("table lifecycle id space exhausted")
}

pub(crate) use uqa_execution::catalog::identity::new_nonzero_catalog_identity;

fn new_table_object_id() -> StorageBackendResult<[u8; 16]> {
    new_nonzero_catalog_identity("table", "object identity")
}

fn new_view_object_id() -> StorageBackendResult<[u8; 16]> {
    new_nonzero_catalog_identity("view", "object identity")
}

fn new_table_storage_generation() -> StorageBackendResult<[u8; 16]> {
    new_nonzero_catalog_identity("table", "storage generation")
}

fn new_sequence_object_id() -> StorageBackendResult<[u8; 16]> {
    new_nonzero_catalog_identity("sequence", "object identity")
}

fn new_sequence_definition_generation() -> StorageBackendResult<[u8; 16]> {
    new_nonzero_catalog_identity("sequence", "definition generation")
}

fn normalize_analyzer_config_value(value: &mut serde_json::Value) {
    if let Some(tokenizer) = value.get_mut("tokenizer") {
        if let Some(name) = tokenizer.as_str() {
            *tokenizer = serde_json::json!({
                "type": name.to_ascii_lowercase().replace('-', "_")
            });
        }
    }
    if let Some(filters) = value
        .get_mut("token_filters")
        .and_then(|v| v.as_array_mut())
    {
        for filter in filters {
            if let Some(name) = filter.as_str() {
                *filter = serde_json::json!({
                    "type": name.to_ascii_lowercase().replace('-', "_")
                });
            }
        }
    }
}

fn parse_analyzer_config(name: &str, config_json: &str) -> std::result::Result<Analyzer, String> {
    let mut value: serde_json::Value = serde_json::from_str(config_json)
        .map_err(|e| format!("analyzer `{name}` config is not valid JSON: {e}"))?;
    normalize_analyzer_config_value(&mut value);
    let analyzer: Analyzer = serde_json::from_value(value)
        .map_err(|e| format!("analyzer `{name}` config is not a valid analyzer: {e}"))?;
    analyzer
        .validate()
        .map_err(|e| format!("analyzer `{name}` config is invalid: {e}"))?;
    Ok(analyzer)
}

fn normalize_analyzer_phase(phase: &str) -> std::result::Result<(String, AnalyzerPhase), String> {
    AnalyzerPhase::normalize(phase)
}

impl Drop for Engine {
    fn drop(&mut self) {
        if self.owns_session_registration {
            let _ = self.close();
            self.session.portals.lock().clear();
            if let Some(backend) = self.storage.backend.as_ref() {
                if backend.in_transaction() {
                    let _ = backend.rollback_transaction();
                }
            }
            for frame in self.session.transactions.lock().iter() {
                drop(frame.pending_notification_commit.lock().take());
            }
            self.row_locks.close_temporary_roles(self.session_id);
            self.row_locks.release_session(self.session_id);
            let _ = self.row_locks.unregister_backend_session(self.session_id);
            self.notification_hub.unregister(self.session_id);
            self.release_automatic_statistics_client();
        }
    }
}

fn initial_random_state() -> SessionRandomState {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_STATE: AtomicU64 = AtomicU64::new(0x4d59_5df4_d0f3_3173);
    random_state_from_seed(NEXT_STATE.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed))
}

fn random_state_from_seed(mut seed: u64) -> SessionRandomState {
    let mut splitmix64 = || {
        seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = seed;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    };
    let state = SessionRandomState {
        s0: splitmix64(),
        s1: splitmix64(),
    };
    if state.s0 == 0 && state.s1 == 0 {
        SessionRandomState::default()
    } else {
        state
    }
}

/// Exact signed single-prior hybrid-search arguments. Keeps
/// [`Engine::hybrid_search`] borrowing-friendly without an explosion of
/// positional parameters.
#[derive(Debug, Clone)]
pub struct HybridSearchParams<'a> {
    pub table: &'a str,
    pub text_field: &'a str,
    pub text_query: &'a str,
    pub vector_field: &'a str,
    pub query_vector: Vec<f32>,
    /// How many KNN candidates to pull from the vector index before
    /// fusion. Tune above `top_k` to widen the recall pool.
    pub knn_pool: usize,
    pub top_k: usize,
}

/// Explicit robust-ranking variant of [`HybridSearchParams`]. This contract
/// applies positive-evidence gating and confidence scaling rather than exact
/// single-prior Bayesian evidence fusion.
#[derive(Debug, Clone)]
pub struct RobustHybridSearchParams<'a> {
    pub table: &'a str,
    pub text_field: &'a str,
    pub text_query: &'a str,
    pub vector_field: &'a str,
    pub query_vector: Vec<f32>,
    /// How many KNN candidates to pull from the vector index before
    /// fusion. Tune above `top_k` to widen the recall pool.
    pub knn_pool: usize,
    /// Confidence-scaling exponent for robust positive-evidence pooling.
    /// Must be finite and in `[0, 1]`.
    pub alpha: f64,
    pub top_k: usize,
}

#[cfg(test)]
mod tests;

mod copy;

use uqa_execution::catalog::sequence::session::{
    SessionLastSequenceReference, SessionSequenceCache, SessionSequenceValue,
};
