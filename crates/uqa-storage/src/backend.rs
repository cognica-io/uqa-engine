//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Persistent storage backend factory.
//!
//! This boundary keeps the engine from constructing SQLite-backed stores
//! directly. Alternative persistent backends can implement the same factory
//! without changing query execution code.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use uqa_analysis::Analyzer;
use uqa_core::{DocId, Value};

use crate::document_store::DocumentStore;
use crate::inverted_index::InvertedIndex;
use crate::vector_index::{VectorIndex, VectorIndexOpenMode, VectorIndexSpec};
use crate::CatalogFacade;

mod handle;
mod name;
#[cfg(test)]
mod retained_tests;
pub use handle::StorageHandle;
pub use name::StorageName;

/// A session's completed record commit usable after the caller classifies its changes as data-only. A provider with cache generations also certifies that catalog, registry, graph and storage-schema generations stayed unchanged. Providers without those generations rely on the caller's classification. This is commit evidence, not a read of the latest database state.
#[derive(Clone)]
pub struct CommittedDataRevision {
    pub revision: crate::key_value::KeyValueReadRevision,
    pub change_version: u64,
}

impl CommittedDataRevision {
    /// Whether this receipt accounts for the only possible logical change since the earlier view. Intervening autonomous tuple updates preserve the cached inputs.
    pub fn follows_catalog_view(
        &self,
        earlier: &crate::key_value::KeyValueReadRevision,
        marks: Option<&dyn crate::mvcc::TupleVersionMarks>,
    ) -> bool {
        self.revision.published_from_catalog_view(earlier, marks)
    }

    pub fn from_receipt(receipt: crate::mvcc::CommitReceipt) -> Self {
        Self::from_publication(receipt.into())
    }

    pub(crate) fn from_publication(publication: crate::mvcc::RecordCommitPublication) -> Self {
        Self {
            change_version: publication.receipt.sequence.as_u64(),
            revision: crate::key_value::KeyValueReadRevision::from_publication(publication),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StorageBackendError {
    #[error(transparent)]
    Memory(#[from] uqa_core::memory::MemoryError),
    #[error(transparent)]
    Cancelled(#[from] uqa_core::QueryCancelled),
    #[error("text analysis failed: {0}")]
    Analysis(#[from] uqa_analysis::AnalysisError),
    #[error("payload serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("payload serialization failed: {0}")]
    Json(#[from] uqa_core::json::JsonDiagnostic),
    #[error("{backend} storage failed: {source}")]
    Backend {
        backend: &'static str,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("{0}")]
    Other(String),
    /// A native diagnostic retains its original owner instead of copying its message across the catalog boundary.
    #[error("{0}")]
    RetainedDiagnostic(#[source] Arc<dyn std::error::Error + Send + Sync>),
    /// An analyzed object reference keeps its binding diagnostic and source when restoration reports an unusable catalog.
    #[error("{0}")]
    CatalogBinding(#[source] Arc<dyn std::error::Error + Send + Sync>),
}

impl StorageBackendError {
    pub fn backend(
        backend: &'static str,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self::Backend {
            backend,
            source: Box::new(source),
        }
    }
}

impl From<uqa_core::ValueRetentionError> for StorageBackendError {
    fn from(error: uqa_core::ValueRetentionError) -> Self {
        match error {
            uqa_core::ValueRetentionError::Memory(error) => Self::Memory(error),
            uqa_core::ValueRetentionError::Cancelled(error) => Self::Cancelled(error),
            error @ uqa_core::ValueRetentionError::Malformed { .. } => {
                Self::backend("value", error)
            }
        }
    }
}

impl From<uqa_core::json::JsonInputError> for StorageBackendError {
    fn from(error: uqa_core::json::JsonInputError) -> Self {
        use uqa_core::json::JsonInputError;
        match error {
            JsonInputError::Diagnostic(error) => Self::Json(error),
            JsonInputError::Memory(error) => Self::Memory(error),
            JsonInputError::Cancelled(error) => Self::Cancelled(error),
            JsonInputError::Image(error) => error.into(),
            JsonInputError::Invalid => Self::Other("invalid JSON input".into()),
        }
    }
}

pub type StorageBackendResult<T> = std::result::Result<T, StorageBackendError>;

/// Process-local identity of one storage transaction context. Clone it for handles sharing that context; allocate a new identity for each independent session. This is not a durable database or transaction ID.
#[derive(Clone, Debug)]
pub struct StorageSessionAffinity(Arc<()>);

impl StorageSessionAffinity {
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(()))
    }
}

impl Default for StorageSessionAffinity {
    fn default() -> Self {
        Self::new()
    }
}

impl PartialEq for StorageSessionAffinity {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for StorageSessionAffinity {}

#[derive(Debug, thiserror::Error)]
#[error("catalog and data backend must share one storage transaction context")]
pub struct StorageSessionMismatch;

/// Opaque transaction checkpoint identity. SQL savepoint names remain engine metadata and are never forwarded into a backend namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StorageSavepointId(u64);

impl StorageSavepointId {
    #[must_use]
    pub fn allocate() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = uqa_core::atomic::try_update_u64(
            &NEXT_ID,
            Ordering::Relaxed,
            Ordering::Relaxed,
            |current| current.checked_add(1),
        )
        .expect("storage savepoint identity space exhausted");
        Self(id)
    }

    pub fn backend_name(self) -> String {
        self.0.to_string()
    }
}

/// Session-bound catalog and physical storage handles created together.
///
/// Both handles must share the same transaction context. Keeping their
/// construction behind one provider prevents a catalog write from escaping
/// through a different connection or transaction than document/index writes.
pub struct PersistentStorageSession {
    pub catalog: Arc<dyn CatalogFacade>,
    pub backend: Arc<dyn PersistentStorageBackend>,
}

/// Stable identity of one durable database. File identities allow engine coordination to extend across independently constructed providers and OS processes; opaque identities coordinate providers inside one process.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PersistentStorageIdentity {
    File(PathBuf),
    Opaque(String),
}

impl PersistentStorageIdentity {
    /// Resolve the stable file identity for a database path. The database file itself may not exist yet because backends materialize it on first write, so a missing file anchors the identity on its canonicalized parent directory instead of failing.
    pub fn for_database_path(path: &Path) -> StorageBackendResult<Self> {
        let path = resolve_final_symlinks(path)?;
        match std::fs::canonicalize(&path) {
            Ok(canonical) => Ok(Self::File(canonical)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let file_name = path.file_name().ok_or_else(|| {
                    StorageBackendError::Other(format!(
                        "database path `{}` has no file name",
                        path.display()
                    ))
                })?;
                let parent = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
                let parent = std::fs::canonicalize(&parent).map_err(|error| {
                    StorageBackendError::Other(format!(
                        "canonicalize database directory `{}`: {error}",
                        parent.display()
                    ))
                })?;
                Ok(Self::File(parent.join(file_name)))
            }
            Err(error) => Err(StorageBackendError::Other(format!(
                "canonicalize database `{}`: {error}",
                path.display()
            ))),
        }
    }
}

fn resolve_final_symlinks(path: &Path) -> StorageBackendResult<PathBuf> {
    let mut current = path.to_path_buf();
    let mut followed = 0usize;
    loop {
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                followed += 1;
                if followed > 40 {
                    return Err(StorageBackendError::Other(format!(
                        "database path `{}` has too many symbolic-link levels",
                        path.display()
                    )));
                }
                let target = std::fs::read_link(&current).map_err(|error| {
                    StorageBackendError::Other(format!(
                        "read database symbolic link `{}`: {error}",
                        current.display()
                    ))
                })?;
                current = if target.is_absolute() {
                    target
                } else {
                    current
                        .parent()
                        .filter(|parent| !parent.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."))
                        .join(target)
                };
            }
            Ok(_) => return Ok(current),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(current),
            Err(error) => {
                return Err(StorageBackendError::Other(format!(
                    "inspect database path `{}`: {error}",
                    current.display()
                )))
            }
        }
    }
}

/// How a catalog/backend pair retains writes between SQL commands. This contract is independent of the physical database's single-writer commit admission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StorageTransactionModel {
    #[default]
    ProviderSerialized,
    /// Private writes, retained readers and savepoints share this database incarnation. Command refresh must preserve evaluated writes and commit must validate their original revisions.
    VersionedConcurrent { database: crate::mvcc::DatabaseId },
}

impl StorageTransactionModel {
    pub fn is_versioned(self) -> bool {
        matches!(self, Self::VersionedConcurrent { .. })
    }
}

impl PersistentStorageSession {
    pub fn new(
        catalog: Arc<dyn CatalogFacade>,
        backend: Arc<dyn PersistentStorageBackend>,
    ) -> Self {
        Self { catalog, backend }
    }

    /// Check the transaction model, database incarnation and session affinity before restoration, migration or attachment. Versioned pairs require a matching reported affinity and backend write cancellation; serialized pairs may omit both capabilities.
    pub fn validate_transaction_affinity(&self) -> StorageBackendResult<()> {
        let affinity = self.backend.transaction_affinity();
        let model = self.backend.transaction_model();
        if self.catalog.transaction_affinity() != affinity
            || self.catalog.transaction_model() != model
            || (model.is_versioned() && affinity.is_none())
        {
            return Err(StorageBackendError::backend(
                "session",
                StorageSessionMismatch,
            ));
        }
        if model.is_versioned() && self.backend.write_cancellation().is_none() {
            return Err(StorageBackendError::Other(
                "versioned storage backend does not expose write cancellation".into(),
            ));
        }
        Ok(())
    }
}

/// Factory for independent sessions over one durable database.
///
/// A provider owns the database-level resource while each returned session
/// owns its transaction state. This is the engine-facing extension point for
/// `SQLite`, redb, and application-defined Key/Value stores.
pub trait PersistentStorageProvider: Send + Sync {
    fn open_session(&self) -> StorageBackendResult<PersistentStorageSession>;

    /// Advertise implemented provider image paths without opening a session or capturing source data. Unsupported providers must opt in alongside their concrete image implementation.
    fn backup_capabilities(&self) -> crate::backup::BackupCapabilities {
        crate::backup::BackupCapabilities::UNSUPPORTED
    }

    /// Capture the installed provider's complete committed image through this already-open owner. The returned source retains the cut independently, excludes private/session state and releases physical reads between calls. Providers without a qualified image mapping reject capture; a generic record or session interface alone does not establish backup support. Export authorization and repository publication belong to their invoking owners.
    fn capture_backup_image(
        &self,
        control: &crate::read_control::StorageReadControl,
    ) -> crate::backup::BackupResult<crate::backup::OwnedBackupImage> {
        control.check()?;
        Err(crate::backup::BackupError::Unsupported(
            "persistent provider image capture",
        ))
    }

    /// Open an autonomous session whose writes can be cancelled by the caller. Versioned factories and wrappers must preserve their catalog/backend pair and forward this construction capability.
    fn open_session_with_cancellation(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<PersistentStorageSession> {
        cancellation.check()?;
        let session = self.open_session()?;
        if session.backend.transaction_model().is_versioned() {
            return Err(StorageBackendError::Other(
                "cancellable independent storage sessions are not implemented by this provider"
                    .into(),
            ));
        }
        Ok(session)
    }

    /// Open handles for initial Engine restoration. Providers may defer catalog schema preparation until `CatalogFacade::initialize_storage` runs inside the owning transaction; ordinary session factories must return an initialized catalog.
    fn open_initial_session(&self) -> StorageBackendResult<PersistentStorageSession> {
        self.open_session()
    }

    /// Return the database identity shared by every session this provider opens. Custom providers that cannot expose a stable identity may keep the default; engines built from the same `Arc` provider still share an in-process coordinator.
    fn storage_identity(&self) -> StorageBackendResult<Option<PersistentStorageIdentity>> {
        Ok(None)
    }

    /// Protect engine-owned auxiliary files with the database's encryption
    /// credential. Encrypted file providers must forward this capability;
    /// `None` declares that their auxiliary storage may be unencrypted.
    fn auxiliary_encryption_key(&self) -> Option<crate::StorageEncryptionKey> {
        None
    }
}

/// A separately addressable family of records in one table's storage generation.
#[derive(Clone, Copy, Debug)]
pub enum RelationVersionRange<'a> {
    Documents,
    BTreeEntries(&'a crate::ValueIndexKey),
}

/// Remaining physical work once SQL has visited the relations it admitted for VACUUM.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StorageReclamation {
    /// A database-wide pass also collects record and backup metadata history.
    Database,
    /// The selected heaps have been collected. Retire abandoned index data and its physical history.
    IndexMaintenance,
}

/// Factory plus transaction surface for persistent table/index storage.
pub trait PersistentStorageBackend: Send + Sync {
    /// Retain the durability obligation of a persistent sequence value until this session completes. Capable wrappers must forward this together with `open_sequence_value_session`; unsupported providers publish sequence values synchronously.
    fn require_sequence_value_durability(&self) -> StorageBackendResult<()> {
        Ok(())
    }

    /// Open an independent sequence value session. A provider may defer WAL synchronization only when the invoking session retains the matching completion obligation. The default retains ordinary synchronous publication.
    fn open_sequence_value_session(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<PersistentStorageSession> {
        self.open_session_with_cancellation(cancellation)
    }

    /// Shared allowance for this session's private state and retained query resources. Versioned wrappers must forward it; nested retained readers keep the original allowance rather than granting another limit.
    fn retention_control(&self) -> Option<crate::read_control::StorageReadControl> {
        None
    }

    /// The pool that performs physical checkpoints owns these observations.
    fn checkpoint_statistics(&self) -> Option<&crate::checkpoints::CheckpointStatistics> {
        None
    }

    /// Atomic auxiliary notification publication and fresh committed recovery. Session wrappers must forward this capability.
    fn notification_publications(
        &self,
    ) -> Option<&dyn crate::notifications::NotificationPublicationStore> {
        None
    }

    /// Original participant admission and logical observations, shared with the paired catalog transaction. Retained readers preserve original attribution without owning completion. Wrappers must forward this capability; SQL access-path coverage remains the execution owner's responsibility.
    fn serializable_session(&self) -> Option<&dyn crate::mvcc::SerializableSession> {
        None
    }

    fn two_phase_session(&self) -> Option<&dyn crate::two_phase::TwoPhaseSession> {
        None
    }

    /// Cancellation for this session's physical write admission and publication. Retained reads and rollback cleanup must remain usable after cancellation. Versioned wrappers must forward the underlying token.
    fn write_cancellation(&self) -> Option<uqa_core::CancellationToken> {
        None
    }

    /// Create an independent transaction context whose writes share the invoking execution's cancellation. Versioned providers must implement this without rebinding another session's token.
    fn open_session_with_cancellation(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<PersistentStorageSession> {
        cancellation.check()?;
        if self.transaction_model().is_versioned() {
            return Err(StorageBackendError::Other(
                "cancellable independent storage sessions are not implemented by this backend"
                    .into(),
            ));
        }
        self.open_session()
    }

    /// Admit a maintenance writer to the invoking operation's existing allowance and write cancellation, while retaining independent transaction completion and cleanup. Capable wrappers must forward this rather than allocate another retention limit.
    fn open_controlled_session(
        &self,
        _control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<PersistentStorageSession> {
        Err(StorageBackendError::Other(
            "controlled independent sessions are not implemented by this backend".into(),
        ))
    }

    /// Bind an independent read-only catalog/backend pair to this exact committed/private view before restoration. Both handles must retain the original snapshot and logical reader attribution without taking ownership of transaction completion. Versioned wrappers must forward this capability.
    fn open_retained_read_session(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<PersistentStorageSession> {
        cancellation.check()?;
        Err(StorageBackendError::Other(
            "retained read sessions are not implemented by this storage backend".into(),
        ))
    }

    /// Retain the committed catalog/data record boundary of the active transaction. The opaque handle remains bound to this exact session and transaction lifetime.
    fn capture_committed_read_boundary(
        &self,
    ) -> StorageBackendResult<Arc<crate::mvcc::CommittedReadBoundary>> {
        Err(StorageBackendError::Other(
            "fixed committed read boundaries are not supported by this backend".into(),
        ))
    }

    /// Bind a read-only catalog/backend pair to the selected committed boundary and this transaction's current private root. Providers must preserve affinity, original allowance and logical reader attribution.
    fn open_read_session_with_private_changes(
        &self,
        _boundary: &crate::mvcc::CommittedReadBoundary,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<PersistentStorageSession> {
        cancellation.check()?;
        Err(StorageBackendError::Other(
            "fixed committed/private read composition is not supported by this backend".into(),
        ))
    }

    /// Transaction ownership shared with the paired catalog. Legacy providers retain serialized Engine writer admission; versioned providers keep private writes and support command refresh without ending the transaction.
    fn transaction_model(&self) -> StorageTransactionModel {
        StorageTransactionModel::ProviderSerialized
    }

    /// Durable identifier allocation independent of logical transaction undo. A missing capability retains serialized allocation; it cannot establish support for concurrent writers. Wrappers must forward the underlying capability.
    fn identifier_allocator(&self) -> Option<&dyn crate::mvcc::IdentifierAllocator> {
        None
    }

    /// The independently visible headers of physical tuple versions on this storage backend.
    /// Model records participate in this database session's transaction and read boundary.
    fn model_store(&self) -> Option<&dyn crate::model_records::ModelStore> {
        None
    }

    fn tuple_version_marks(&self) -> Option<&dyn crate::mvcc::TupleVersionMarks> {
        None
    }

    /// Database-wide membership addressed by physical tuple headers.
    fn multi_xacts(&self) -> Option<&dyn crate::mvcc::MultiXactStore> {
        None
    }

    /// Identity shared with the paired catalog's transaction context. Wrappers must delegate this when their underlying backend reports an identity.
    fn transaction_affinity(&self) -> Option<StorageSessionAffinity> {
        None
    }

    /// Return the stable database identity for independently constructed engines over this backend. File identities also enable cross-process row-lock coordination.
    fn storage_identity(&self) -> StorageBackendResult<Option<PersistentStorageIdentity>> {
        Ok(None)
    }

    /// Return the encryption credential for database-owned auxiliary files,
    /// including engines constructed directly from this backend.
    fn auxiliary_encryption_key(&self) -> Option<crate::StorageEncryptionKey> {
        None
    }

    /// Open a transaction-isolated catalog/backend pair over the same durable database. Engines constructed from already-open backends retain this factory so a row-lock recheck can read the latest committed tuple while the caller's statement snapshot remains pinned.
    fn open_session(&self) -> StorageBackendResult<PersistentStorageSession> {
        Err(StorageBackendError::Other(
            "independent sessions are not implemented for this persistent backend".into(),
        ))
    }

    /// Whether an independently pinned read session can remain open while another session writes the same database. Backends that return `false` use a detached fixed snapshot for `REPEATABLE READ` and `SERIALIZABLE` transactions.
    fn supports_concurrent_pinned_read_and_write(&self) -> bool {
        false
    }

    fn document_store(&self, table: &str) -> Box<dyn DocumentStore>;

    /// Restore a writable document handle with its original admitted name and boxed allocation. Providers must implement this ownership boundary explicitly; the ordinary factory cannot establish allocation admission after construction.
    fn document_store_with_control(
        &self,
        _table: StorageName,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<StorageHandle<dyn DocumentStore>> {
        control.check()?;
        Err(StorageBackendError::Other(
            "controlled document handles are not implemented by this backend".into(),
        ))
    }

    /// Upgrade backend-owned document records before table handles are restored. Implementations must make the rewrite atomic and idempotent.
    fn migrate_document_storage(&self) -> StorageBackendResult<()> {
        Ok(())
    }

    fn inverted_index(&self, table: &str, analyzer: Analyzer) -> Box<dyn InvertedIndex>;

    /// Open an ordinary text index with caller-selected analyzer resources and revisions.
    fn inverted_index_with_bindings(
        &self,
        _table: &str,
        _bindings: crate::inverted_index::AnalyzerBindings,
    ) -> StorageBackendResult<Box<dyn InvertedIndex>> {
        Err(StorageBackendError::Other(
            "this backend cannot open a text index with supplied analyzer bindings".into(),
        ))
    }

    /// Restore a writable text-index handle sharing the original admitted name and lazy default. Construction must not resolve resources or retain the input cancellation signal.
    fn inverted_index_with_control(
        &self,
        _table: StorageName,
        _default: crate::inverted_index::AnalyzerDefault,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<StorageHandle<dyn InvertedIndex>> {
        control.check()?;
        Err(StorageBackendError::Other(
            "controlled inverted-index handles are not implemented by this backend".into(),
        ))
    }

    /// Upgrade backend-owned inverted-index values before table handles are
    /// restored. Implementations must make the rewrite atomic and idempotent.
    fn migrate_inverted_index_storage(&self) -> StorageBackendResult<()> {
        Ok(())
    }

    /// Upgrade canonical summaries and trained cells inside the initial
    /// transaction, after table namespace migration and before opening indexes.
    fn migrate_vector_storage(
        &self,
        _catalog: &dyn crate::CatalogFacade,
    ) -> StorageBackendResult<()> {
        Ok(())
    }

    fn vector_index(
        &self,
        table: &str,
        field: &str,
        dimensions: u32,
        spec: VectorIndexSpec,
        mode: VectorIndexOpenMode,
    ) -> StorageBackendResult<Box<dyn VectorIndex>>;

    /// Restore the canonical vector field under its original admitted table and field names. This opens the existing exact vector records without loading or rebuilding a catalog-selected acceleration index. The concrete box and any shared handle state retain their construction allowance; completed handles do not retain input cancellation.
    fn canonical_vector_index_with_control(
        &self,
        _table: StorageName,
        _field: StorageName,
        _dimensions: u32,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<StorageHandle<dyn VectorIndex>> {
        control.check()?;
        Err(StorageBackendError::Other(
            "controlled canonical vector handles are not implemented by this backend".into(),
        ))
    }

    /// Open a catalog-bound `DiskANN` owner on this exact backend session. Creation joins the active catalog transaction and returns an initialized index; restoration never builds missing state.
    fn diskann_index(
        &self,
        _binding: crate::diskann_index::DiskANNIndexBinding<'_>,
        _options: crate::diskann_index::DiskANNIndexOptions,
        _temporary: &crate::diskann_index::build::DiskANNTemporaryBudget,
        _mode: VectorIndexOpenMode,
    ) -> StorageBackendResult<Box<dyn VectorIndex>> {
        Err(StorageBackendError::Other(
            "this backend does not support catalog-bound DiskANN indexes".into(),
        ))
    }

    /// Capture a finite change-journal pass without loading graph or resident PQ data. The returned handle uses this exact session's active transactions and preserves its original catalog, coverage and resource controls; wrappers supporting `DiskANN` maintenance must forward it.
    fn diskann_journal_pruner(
        &self,
        _binding: crate::diskann_index::DiskANNIndexBinding<'_>,
        _max_record_bytes: usize,
    ) -> StorageBackendResult<Box<dyn crate::diskann_index::changes::DiskANNJournalPruner>> {
        Err(StorageBackendError::Other(
            "this backend does not support DiskANN journal maintenance".into(),
        ))
    }

    /// Retain one actual committed canonical/catalog view for exact change accounting, pruning and one evaluated rebuild. Construction never completes this session's enclosing transaction or reloads the old resident graph.
    fn diskann_maintenance_source(
        &self,
        _binding: crate::diskann_index::DiskANNIndexBinding<'_>,
        _max_record_bytes: usize,
    ) -> StorageBackendResult<Box<dyn crate::diskann_index::maintenance::DiskANNMaintenanceSource>>
    {
        Err(StorageBackendError::Other(
            "this backend does not support DiskANN rebuild maintenance".into(),
        ))
    }

    fn retire_diskann_index(
        &self,
        _binding: crate::diskann_index::DiskANNIndexBinding<'_>,
    ) -> StorageBackendResult<()> {
        Err(StorageBackendError::Other(
            "this backend does not support DiskANN retirement".into(),
        ))
    }

    fn drop_vector_index_metadata(&self, _table: &str, _field: &str) -> StorageBackendResult<()> {
        Ok(())
    }

    /// Whether this backend maps logical `btree` indexes to durable postings.
    fn persists_btree_indexes(&self) -> bool {
        false
    }

    /// `Some(entries)` is a complete persisted index; `None` means it has not
    /// been built yet and the engine must backfill it from documents once.
    fn load_btree_index(
        &self,
        _table: &str,
        _field: &crate::ValueIndexKey,
    ) -> StorageBackendResult<Option<Vec<(DocId, Value)>>> {
        Ok(None)
    }

    /// Visit every previously evaluated entry in increasing identity order on one retained read boundary. False, without callbacks, means the index is unbuilt. Providers retaining B-tree indexes must implement this operation; silently declining an unsupported reader would reevaluate previously stored expression keys. A callback may capture values but must not reenter persistence. Consumer errors stop before the next entry and must propagate unchanged.
    fn visit_btree_index_entries(
        &self,
        _table: &str,
        _field: &crate::ValueIndexKey,
        _visit: &mut dyn FnMut(DocId, Value) -> StorageBackendResult<()>,
    ) -> StorageBackendResult<bool> {
        Err(StorageBackendError::Other(
            "persistent provider does not support ordered stored-key reads".into(),
        ))
    }

    fn btree_index_fields(&self, _table: &str) -> StorageBackendResult<Vec<crate::ValueIndexKey>> {
        Ok(Vec::new())
    }

    /// Probe complete durable postings by Core value equality on the caller's transaction boundary, without hydrating the field. `None` declines an unbuilt index, unsupported value/comparison domain, or snapshot representation. A supported probe must decline if any stored key requires a fallible or typed SQL comparison; NULL matches only the stored NULL bucket. IDs are sorted and unique, including private replacements and deletions.
    fn probe_btree_index_equal(
        &self,
        _table: &str,
        _field: &crate::ValueIndexKey,
        _value: &Value,
    ) -> StorageBackendResult<Option<Vec<DocId>>> {
        Ok(None)
    }

    /// Open a seekable value/identity traversal of a complete scalar index on this snapshot. A provider that cannot supply the specified order or visibility returns None before producing any identities.
    fn ordered_btree_range(
        &self,
        _table: &str,
        _field: &crate::ValueIndexKey,
        _low: std::ops::Bound<&Value>,
        _high: std::ops::Bound<&Value>,
        _descending: bool,
    ) -> StorageBackendResult<Option<Box<dyn crate::btree_index::OrderedIndexCursor>>> {
        Ok(None)
    }

    /// Probe complete durable postings whose values lie between two ends as Core orders them, each end inclusive, exclusive or open, on the caller's transaction boundary and without hydrating the field. Identities are returned in increasing order. `None` declines the same cases as `probe_btree_index_equal`, an end without a key, and a selection that exceeds the session's memory.
    fn probe_btree_index_range(
        &self,
        _table: &str,
        _field: &crate::ValueIndexKey,
        _low: std::ops::Bound<&Value>,
        _high: std::ops::Bound<&Value>,
    ) -> StorageBackendResult<Option<Vec<DocId>>> {
        Ok(None)
    }

    /// Visit complete equality candidates in increasing identity order without retaining the result population. Returns false, without calling `visit`, for the same unsupported cases as `probe_btree_index_equal`. Returning false from `visit` stops a supported probe. The callback runs inside the provider read and must not reenter that provider.
    fn visit_btree_index_equal(
        &self,
        _table: &str,
        _field: &crate::ValueIndexKey,
        _value: &Value,
        _visit: &mut dyn FnMut(DocId) -> bool,
    ) -> StorageBackendResult<bool> {
        Ok(false)
    }

    /// Read one previously evaluated key on the caller's retained transaction boundary, without loading the posting collection. An unbuilt index is distinct from an absent row and a stored NULL.
    fn read_btree_index_entry(
        &self,
        _table: &str,
        _field: &crate::ValueIndexKey,
        _doc_id: DocId,
    ) -> StorageBackendResult<crate::ValueIndexEntry> {
        if self.persists_btree_indexes() {
            return Err(crate::StorageBackendError::Other(
                "point reads of stored B-tree entries are not implemented for this backend".into(),
            ));
        }
        Ok(crate::ValueIndexEntry::Unbuilt)
    }

    /// Fields whose persisted posting support was found inconsistent during a
    /// schema migration. The engine repairs these at its explicit open-time
    /// write boundary and clears each durable retry marker only after success.
    fn btree_index_repairs(&self) -> StorageBackendResult<Vec<(String, crate::ValueIndexKey)>> {
        Ok(Vec::new())
    }

    fn clear_btree_index_repair(
        &self,
        _table: &str,
        _field: &crate::ValueIndexKey,
    ) -> StorageBackendResult<()> {
        Ok(())
    }

    fn replace_btree_index(
        &self,
        _table: &str,
        _field: &crate::ValueIndexKey,
        _values: &[(DocId, Value)],
    ) -> StorageBackendResult<()> {
        Ok(())
    }

    /// Repair sparse support differences without requiring capable backends
    /// to rewrite every already-valid posting. The complete replacement is
    /// supplied for the storage-neutral fallback.
    fn repair_btree_index(
        &self,
        table: &str,
        field: &crate::ValueIndexKey,
        complete: &[(DocId, Value)],
        _stale_doc_ids: &[DocId],
        _missing: &[(DocId, Value)],
    ) -> StorageBackendResult<()> {
        self.replace_btree_index(table, field, complete)
    }

    /// Replace several complete indexes for one table atomically. Backends
    /// may override this to share one transaction and prepared statements.
    fn replace_btree_indexes(
        &self,
        table: &str,
        indexes: &[(&crate::ValueIndexKey, &[(DocId, Value)])],
    ) -> StorageBackendResult<()> {
        for (field, values) in indexes {
            self.replace_btree_index(table, field, values)?;
        }
        Ok(())
    }

    fn apply_btree_index_write(
        &self,
        _table: &str,
        _doc_id: DocId,
        _values: Option<&BTreeMap<crate::ValueIndexKey, Value>>,
    ) -> StorageBackendResult<()> {
        Ok(())
    }

    /// Write the index entries of a document whose identity no document of the table ever had, as the caller has established from the identity watermark of `namespace`. A provider that keys its entries by that namespace may write them without reading what they would replace; the default writes them as any other document's.
    fn apply_unused_btree_index_write(
        &self,
        table: &str,
        doc_id: DocId,
        values: &BTreeMap<crate::ValueIndexKey, Value>,
        namespace: crate::document_store::identifiers::DocumentIdNamespace,
    ) -> StorageBackendResult<()> {
        let _ = namespace;
        self.apply_btree_index_write(table, doc_id, Some(values))
    }

    fn drop_btree_index(
        &self,
        _table: &str,
        _field: &crate::ValueIndexKey,
    ) -> StorageBackendResult<()> {
        Ok(())
    }

    fn clear_btree_indexes(&self, _table: &str) -> StorageBackendResult<()> {
        Ok(())
    }

    /// Collect obsolete revisions in one physical range without disturbing its readers. The count excludes the retained predecessor. A backend that exposes only database-wide collection returns `None`; an eager store has zero obsolete revisions.
    fn reclaim_relation_versions(
        &self,
        _name: &str,
        _namespace: crate::document_store::identifiers::DocumentIdNamespace,
        _range: RelationVersionRange<'_>,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<Option<u64>> {
        control.check()?;
        Ok((!self.transaction_model().is_versioned()).then_some(0))
    }

    /// Reclaim obsolete logical records and history outside a transaction without rewriting the whole physical database. Versioned providers must implement this capability; stores that eagerly remove obsolete values may keep the default.
    fn reclaim_obsolete(&self) -> StorageBackendResult<()> {
        if self.transaction_model().is_versioned() {
            return Err(StorageBackendError::Other(
                "versioned storage reclamation is not implemented by this backend".into(),
            ));
        }
        Ok(())
    }

    /// Finish collection outside the relation transactions. Providers with only a database-wide collector retain their existing behavior.
    fn finish_reclamation(&self, _scope: StorageReclamation) -> StorageBackendResult<()> {
        self.reclaim_obsolete()
    }

    /// Reclaim backend-owned storage and compact the physical database outside a transaction. Backends whose logical stores eagerly remove obsolete values may keep the no-op default; durable backends with file-level compaction should override it.
    fn vacuum(&self) -> StorageBackendResult<()> {
        Ok(())
    }

    fn begin_transaction(&self) -> StorageBackendResult<()>;

    /// Begin a transaction whose first operation is expected to be a read.
    /// Backends with distinct lock modes may defer write-lock acquisition;
    /// the default preserves existing transaction semantics.
    fn begin_read_transaction(&self) -> StorageBackendResult<()> {
        self.begin_transaction()
    }

    /// Begin an atomic transaction that may remain read-only or perform writes after its initial reads. Backends without read-to-write promotion acquire a writer transaction immediately.
    fn begin_upgradeable_transaction(&self) -> StorageBackendResult<()> {
        self.begin_transaction()
    }

    /// Advance command visibility without ending the active logical transaction or replaying its writes. SQL isolation controls when this is permitted. Providers without logical snapshot refresh reject the request.
    fn refresh_transaction_snapshot(
        &self,
        _cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<()> {
        Err(StorageBackendError::Other(
            "transaction snapshot refresh is not supported by this backend".into(),
        ))
    }

    /// Refresh the committed rows, indexes and catalog used by SQL. Physical tuple observations have their own visibility boundary.
    fn refresh_sql_snapshot(
        &self,
        cancellation: &uqa_core::CancellationToken,
    ) -> StorageBackendResult<()> {
        self.refresh_transaction_snapshot(cancellation)
    }

    /// Whether this session currently owns a pinned storage transaction.
    fn in_transaction(&self) -> bool;

    /// Whether the current transaction changed user data, catalog or index state. Engine uses this to enforce read-only statement transactions, including unclassified helper writes. Typed auxiliary notification publication is excluded and never grants ordinary write access.
    fn transaction_has_written(&self) -> StorageBackendResult<bool>;

    /// Backend commit generation visible to this session, when available.
    /// A changing value invalidates session-local catalog and index caches.
    fn change_version(&self) -> StorageBackendResult<Option<u64>> {
        Ok(None)
    }

    /// Visible generation of the rows and catalog used by SQL caches. A versioned provider can exclude independent physical tuple changes.
    fn catalog_change_version(&self) -> StorageBackendResult<Option<u64>> {
        self.change_version()
    }

    /// Exact identity of the current committed and private record view for cache reuse. Equal identities guarantee equal record visibility, including after savepoint undo; providers without this capability return `None`. This process-local token must never be persisted or substituted for SQL isolation or serializable observations.
    fn read_view_revision(
        &self,
    ) -> StorageBackendResult<Option<crate::key_value::KeyValueReadRevision>> {
        Ok(None)
    }

    /// Evidence for adopting this session's last completed commit after the caller classifies it as data-only, without opening a new snapshot. A provider whose catalog exposes cache generations must also prove catalog/registry/graph/schema preservation; an untracked catalog relies on the caller's classification. Return `None` while a transaction is active, after rollback/read-only completion, or when the required proof is unavailable. Later peer commits must not be folded into this revision. The default retains ordinary refresh.
    fn committed_data_revision(&self) -> StorageBackendResult<Option<CommittedDataRevision>> {
        Ok(None)
    }

    /// The publication of this session's last successful write, including definition changes. Capture it before opening another transaction, which clears the receipt.
    fn completed_publication(&self) -> Option<crate::mvcc::RecordCommitPublication> {
        None
    }

    /// A value that changes whenever any session or process commits to this database, read without a transaction of this session. Two equal values prove that no commit lies between the two reads, so whatever was read from the committed state in between still is that state. `None` when the backend has no such monitor; a caller then reads the committed state again.
    fn commit_monitor_version(&self) -> StorageBackendResult<Option<u64>> {
        Ok(None)
    }

    /// Latest generation of SQL rows and catalog inputs, independently of the session's pinned transaction. Physical tuple metadata alone can preserve this generation.
    fn catalog_monitor_version(&self) -> StorageBackendResult<Option<u64>> {
        self.commit_monitor_version()
    }

    /// Whether reading [`Self::change_version`] can proceed while this session owns its pinned transaction. An independent monitor can also be unsafe for a reader when a pending writer is waiting for that reader's lock.
    fn change_version_monitor_is_nonblocking(&self) -> StorageBackendResult<bool> {
        Ok(true)
    }

    /// Pin the transaction's read snapshot before cache restoration.
    fn pin_transaction_snapshot(&self) -> StorageBackendResult<()> {
        Ok(())
    }

    /// Freeze transaction-private records and resolve immutable publication inputs without making them visible. The caller must finish all evaluated writes first. Repeated preparation retains the same batch; COMMIT still validates current heads and derived-effect versions, and ROLLBACK remains available. Providers without separate preparation keep their existing commit path.
    fn prepare_transaction_commit(&self) -> StorageBackendResult<()> {
        Ok(())
    }

    fn commit_transaction(&self) -> StorageBackendResult<()>;

    fn rollback_transaction(&self) -> StorageBackendResult<()>;

    fn savepoint(&self, id: StorageSavepointId) -> StorageBackendResult<()>;

    fn release_savepoint(&self, id: StorageSavepointId) -> StorageBackendResult<()>;

    fn rollback_to_savepoint(&self, id: StorageSavepointId) -> StorageBackendResult<()>;
}

#[cfg(all(test, unix))]
mod identity_tests {
    use super::*;

    #[test]
    fn dangling_database_symlink_keeps_the_target_identity_after_creation() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("target.db");
        let link = directory.path().join("database.db");
        symlink("target.db", &link).unwrap();

        let before = PersistentStorageIdentity::for_database_path(&link).unwrap();
        std::fs::File::create(&target).unwrap();
        let after = PersistentStorageIdentity::for_database_path(&link).unwrap();

        assert_eq!(before, after);
        assert_eq!(
            after,
            PersistentStorageIdentity::File(target.canonicalize().unwrap())
        );
    }
}
