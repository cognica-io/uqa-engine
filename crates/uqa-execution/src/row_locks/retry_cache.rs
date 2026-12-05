//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Work-memory-bounded committed-row override store for tuple-local row-lock rechecks. One instance exists per SQL statement; every locking scope of the statement shares it so repeated occurrences of one changed tuple fetch the committed override exactly once.

use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use std::collections::HashMap;
use std::sync::Arc;
use tempfile::TempDir;
use uqa_core::DocId;
use uqa_sql::SQLError;
use uqa_storage::document_store::{image::DocumentImageHeader, Document};
use uqa_storage::StoredDocument;

pub trait CommittedRowSource {
    fn get_committed_document(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
    ) -> Result<Option<StoredDocument>, SQLError>;
}

pub struct RowLockRetryCache {
    state: Mutex<RetryCacheState>,
    row_locks: Arc<crate::row_locks::RowLockManager>,
    _change_observation: crate::row_locks::RowChangeObservation,
    snapshot_baseline: Mutex<crate::row_locks::RowChangeBaseline>,
}

struct RetryCacheState {
    budget_bytes: usize,
    memory_bytes: usize,
    memory: HashMap<Vec<u8>, Vec<u8>>,
    disk: Option<DiskRetryCache>,
}

struct DiskRetryCache {
    connection: rusqlite::Connection,
    _directory: TempDir,
}

/// Latest committed image of one row selected under a pending row lock. A primary-key rewrite surfaces the successor identity so the recheck can lock and return the row the blocker moved the tuple to.
#[derive(Clone)]
pub enum RetryRowOverride {
    Deleted,
    Present {
        doc_id: uqa_core::DocId,
        document: StoredDocument,
    },
}

impl RowLockRetryCache {
    pub fn new(
        budget_bytes: usize,
        row_locks: Arc<crate::row_locks::RowLockManager>,
        snapshot_baseline: crate::row_locks::RowChangeBaseline,
    ) -> Self {
        let change_observation = row_locks.begin_change_observation();
        Self {
            state: Mutex::new(RetryCacheState {
                budget_bytes: budget_bytes.max(1),
                memory_bytes: 0,
                memory: HashMap::new(),
                disk: None,
            }),
            row_locks,
            _change_observation: change_observation,
            snapshot_baseline: Mutex::new(snapshot_baseline),
        }
    }

    pub fn set_snapshot_baseline(&self, baseline: crate::row_locks::RowChangeBaseline) {
        *self.snapshot_baseline.lock() = baseline;
    }

    /// Report whether another transaction committed a change to `doc_id` that conflicts with the requested lock strength after this statement's snapshot, following primary-key rewrites to the final target identity. `PostgreSQL` 18 does not recheck a `FOR KEY SHARE` candidate after a compatible non-key update, so compatible mutation strengths return `None` here.
    pub fn conflicting_change_target_since_snapshot(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
        strength: uqa_sql::ast::LockStrength,
    ) -> Result<crate::row_locks::RowChangeTarget, SQLError> {
        let baseline = self.snapshot_baseline.lock().clone();
        self.row_locks
            .conflicting_change_target_after(table, doc_id, &baseline, strength)
    }

    /// Fetch the latest committed image for a changed candidate row, memoized per (table, original doc id, lock strength) across duplicate occurrences in the statement. Different strengths cannot share an image because a non-key update may proceed after `FOR KEY SHARE` but conflict with a stronger later scope.
    pub fn committed_override(
        &self,
        source: &dyn CommittedRowSource,
        table: &str,
        original_doc_id: uqa_core::DocId,
        target_doc_id: uqa_core::DocId,
        strength: uqa_sql::ast::LockStrength,
    ) -> Result<RetryRowOverride, SQLError> {
        let key = retry_row_key(table, original_doc_id, strength);
        if let Some(value) = self.lookup(&key)? {
            return decode_override(&value);
        }
        let document = source.get_committed_document(table, target_doc_id)?;
        let row_override = match document {
            Some(document) => RetryRowOverride::Present {
                doc_id: target_doc_id,
                document,
            },
            None => RetryRowOverride::Deleted,
        };
        self.insert(key, encode_override(&row_override)?)?;
        Ok(row_override)
    }

    fn lookup(&self, key: &[u8]) -> Result<Option<Vec<u8>>, SQLError> {
        let state = self.state.lock();
        match &state.disk {
            Some(disk) => disk.lookup(key),
            None => Ok(state.memory.get(key).cloned()),
        }
    }

    fn insert(&self, key: Vec<u8>, encoded: Vec<u8>) -> Result<(), SQLError> {
        let mut state = self.state.lock();
        if let Some(disk) = state.disk.as_mut() {
            return disk.insert(&key, &encoded);
        }
        if state.memory.contains_key(&key) {
            return Ok(());
        }
        let entry_bytes = key
            .len()
            .checked_add(encoded.len())
            .ok_or_else(|| SQLError::Internal("row-lock retry cache entry size overflow".into()))?;
        let would_exceed = state
            .memory_bytes
            .checked_add(entry_bytes)
            .is_none_or(|bytes| bytes > state.budget_bytes);
        if would_exceed {
            state.migrate_to_disk()?;
            return state
                .disk
                .as_mut()
                .ok_or_else(|| SQLError::Internal("row-lock retry cache spill is absent".into()))?
                .insert(&key, &encoded);
        }
        state.memory_bytes += entry_bytes;
        state.memory.insert(key, encoded);
        Ok(())
    }
}

fn encode_override(row: &RetryRowOverride) -> Result<Vec<u8>, SQLError> {
    let (image, header) = match row {
        RetryRowOverride::Deleted => (None, None),
        RetryRowOverride::Present { doc_id, document } => (
            Some((*doc_id, document.fields())),
            Some(DocumentImageHeader::from(document.metadata())),
        ),
    };
    let mut encoded = Vec::new();
    ciborium::ser::into_writer(&image, &mut encoded)
        .map_err(|error| SQLError::Internal(format!("encode row-lock retry override: {error}")))?;
    if let Some(header) = header {
        encoded.extend_from_slice(header.as_ref());
    }
    Ok(encoded)
}

fn decode_override(mut bytes: &[u8]) -> Result<RetryRowOverride, SQLError> {
    let image: Option<(DocId, Document)> = ciborium::de::from_reader(&mut bytes)
        .map_err(|error| SQLError::Internal(format!("decode row-lock retry override: {error}")))?;
    let Some((doc_id, fields)) = image else {
        if !bytes.is_empty() {
            return Err(SQLError::Internal(
                "trailing row-lock retry override bytes".into(),
            ));
        }
        return Ok(RetryRowOverride::Deleted);
    };
    let metadata = DocumentImageHeader::decode(bytes)
        .map_err(|error| SQLError::Internal(format!("decode row-lock retry header: {error}")))?;
    Ok(RetryRowOverride::Present {
        doc_id,
        document: StoredDocument::with_metadata(fields, metadata),
    })
}

fn retry_row_key(
    table: &str,
    doc_id: uqa_core::DocId,
    strength: uqa_sql::ast::LockStrength,
) -> Vec<u8> {
    let mut key = Vec::with_capacity(32 + table.len());
    key.extend_from_slice(b"\0uqa-retry-row\0");
    key.extend_from_slice(&(table.len() as u64).to_be_bytes());
    key.extend_from_slice(table.as_bytes());
    key.extend_from_slice(&doc_id.to_be_bytes());
    key.push(match strength {
        uqa_sql::ast::LockStrength::ForKeyShare => 0,
        uqa_sql::ast::LockStrength::ForShare => 1,
        uqa_sql::ast::LockStrength::ForNoKeyUpdate => 2,
        uqa_sql::ast::LockStrength::ForUpdate => 3,
    });
    key
}

impl RetryCacheState {
    fn migrate_to_disk(&mut self) -> Result<(), SQLError> {
        if self.disk.is_some() {
            return Ok(());
        }
        self.migrate_into_disk(DiskRetryCache::new()?)
    }

    fn migrate_into_disk(&mut self, mut disk: DiskRetryCache) -> Result<(), SQLError> {
        disk.insert_all(&self.memory)?;
        self.memory.clear();
        self.memory_bytes = 0;
        self.disk = Some(disk);
        Ok(())
    }
}

impl DiskRetryCache {
    fn new() -> Result<Self, SQLError> {
        let directory = tempfile::Builder::new()
            .prefix("uqa-row-lock-retry-")
            .tempdir()
            .map_err(|error| {
                SQLError::Internal(format!("create row-lock retry cache directory: {error}"))
            })?;
        let connection = crate::temporary_database::open(&directory.path().join("cache.sqlite"))
            .map_err(|error| SQLError::Internal(format!("open row-lock retry cache: {error}")))?;
        connection
            .execute_batch(
                "PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF; CREATE TABLE retry_cache (cache_key BLOB PRIMARY KEY, cache_value BLOB NOT NULL) WITHOUT ROWID",
            )
            .map_err(|error| {
                SQLError::Internal(format!("initialize row-lock retry cache: {error}"))
            })?;
        Ok(Self {
            connection,
            _directory: directory,
        })
    }

    fn lookup(&self, key: &[u8]) -> Result<Option<Vec<u8>>, SQLError> {
        self.connection
            .query_row(
                "SELECT cache_value FROM retry_cache WHERE cache_key = ?1",
                [key],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| SQLError::Internal(format!("read row-lock retry cache: {error}")))
    }

    fn insert(&mut self, key: &[u8], value: &[u8]) -> Result<(), SQLError> {
        self.connection
            .execute(
                "INSERT OR IGNORE INTO retry_cache(cache_key, cache_value) VALUES (?1, ?2)",
                (key, value),
            )
            .map_err(|error| SQLError::Internal(format!("write row-lock retry cache: {error}")))?;
        Ok(())
    }

    fn insert_all(&mut self, entries: &HashMap<Vec<u8>, Vec<u8>>) -> Result<(), SQLError> {
        let transaction = self.connection.transaction().map_err(|error| {
            SQLError::Internal(format!("begin row-lock retry cache spill: {error}"))
        })?;
        {
            let mut statement = transaction
                .prepare(
                    "INSERT OR IGNORE INTO retry_cache(cache_key, cache_value) VALUES (?1, ?2)",
                )
                .map_err(|error| {
                    SQLError::Internal(format!("prepare row-lock retry cache spill: {error}"))
                })?;
            for (key, value) in entries {
                statement.execute((key, value)).map_err(|error| {
                    SQLError::Internal(format!("spill row-lock retry cache entry: {error}"))
                })?;
            }
        }
        transaction.commit().map_err(|error| {
            SQLError::Internal(format!("commit row-lock retry cache spill: {error}"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_storage::{DocumentMetadata, TupleLocation};

    #[test]
    fn retry_images_preserve_all_document_id_bits_and_the_stored_version() {
        let location = TupleLocation::new(u32::MAX - 1, TupleLocation::MAX_OFFSET).unwrap();
        let metadata = DocumentMetadata::with_tuple_xmin(u32::MAX)
            .with_tuple_location(location)
            .with_tuple_command_id(u32::MAX - 1);
        let fields = Document::from([("field".into(), uqa_core::Value::Null)]);
        let original = StoredDocument::with_metadata(fields, metadata);
        let encoded = encode_override(&RetryRowOverride::Present {
            doc_id: u64::MAX,
            document: original.clone(),
        })
        .unwrap();
        let header = DocumentImageHeader::from(metadata);
        assert!(encoded.ends_with(header.as_ref()));
        assert!(decode_override(&encoded[..encoded.len() - 1]).is_err());
        let mut disk = DiskRetryCache::new().unwrap();
        disk.insert(b"row", &encoded).unwrap();
        for bytes in [encoded, disk.lookup(b"row").unwrap().unwrap()] {
            let RetryRowOverride::Present { doc_id, document } = decode_override(&bytes).unwrap()
            else {
                panic!("missing row")
            };
            assert_eq!(doc_id, u64::MAX);
            assert_eq!(document, original);
        }
    }

    #[test]
    fn retry_images_reject_trailing_bytes_for_present_and_deleted_rows() {
        for row in [
            RetryRowOverride::Deleted,
            RetryRowOverride::Present {
                doc_id: 0,
                document: StoredDocument::new(Document::new()),
            },
        ] {
            let mut encoded = encode_override(&row).unwrap();
            let decoded = decode_override(&encoded).unwrap();
            assert_eq!(
                std::mem::discriminant(&decoded),
                std::mem::discriminant(&row)
            );
            encoded.push(0);
            assert!(decode_override(&encoded).is_err());
        }
    }

    fn cache_directory(disk: &DiskRetryCache) -> std::path::PathBuf {
        std::path::Path::new(disk.connection.path().expect("persistent retry cache"))
            .parent()
            .expect("private cache directory")
            .to_path_buf()
    }

    #[test]
    fn failed_retry_cache_migration_preserves_memory_entries() {
        let key = b"row".to_vec();
        let value = b"value".to_vec();
        let mut state = RetryCacheState {
            budget_bytes: 1,
            memory_bytes: key.len() + value.len(),
            memory: HashMap::from([(key.clone(), value.clone())]),
            disk: None,
        };
        let disk = DiskRetryCache::new().unwrap();
        let path = cache_directory(&disk);
        disk.connection
            .execute("DROP TABLE retry_cache", [])
            .unwrap();

        assert!(state.migrate_into_disk(disk).is_err());
        assert_eq!(state.memory.get(&key), Some(&value));
        assert_eq!(state.memory_bytes, key.len() + value.len());
        assert!(state.disk.is_none());
        assert!(!path.exists());
    }

    #[cfg(not(target_os = "emscripten"))]
    #[test]
    fn committed_retry_images_are_encrypted_and_removed_with_the_owner() {
        const SECRET: &[u8] = b"private-committed-row-retry-secret-marker";
        let mut disk = DiskRetryCache::new().unwrap();
        let path = cache_directory(&disk);
        disk.insert_all(&HashMap::from([(b"row".to_vec(), SECRET.to_vec())]))
            .unwrap();
        assert_eq!(disk.lookup(b"row").unwrap().as_deref(), Some(SECRET));
        for entry in std::fs::read_dir(&path).unwrap() {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            assert!(!bytes.windows(SECRET.len()).any(|bytes| bytes == SECRET));
        }
        drop(disk);
        assert!(!path.exists());
    }
}
