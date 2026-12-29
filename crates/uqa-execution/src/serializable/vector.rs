//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Observe the candidate corpus of an executing vector search, independently of physical ANN structures.

use std::{ops::Bound::Included, sync::Arc};

use uqa_core::{
    memory::{Budgeted, BudgetedVec},
    DocId, PostingList,
};
use uqa_sql::{ast::ColumnDef, SQLError};
use uqa_storage::{
    mvcc::{SerializableKeySpace, SerializablePredicate},
    read_control::StorageReadControl,
    vector_index::validate_vector_values,
    StorageBackendError, StorageBackendResult, VectorIndex,
};

use super::{field::prefix as field_prefix, SerializableRelationRead, SerializableWrites};
use crate::{cumulative::RelationObservation, storage_errors::storage_error};
use uqa_storage::vector_index::VectorQueryResult;

/// Retain the original participant with the already-selected index snapshot. Metadata inspection and unused operator contexts do not register a read.
pub fn observe_snapshot(
    read: Option<&SerializableRelationRead>,
    columns: &[ColumnDef],
    field: &str,
    index: Arc<dyn VectorIndex>,
) -> StorageBackendResult<Arc<dyn VectorIndex>> {
    Ok(VectorAccess::bind(read, columns, field, None)?.snapshot(index))
}

/// Execute against a retained live index guard without copying its corpus just to attach an observer.
pub fn search_knn(
    index: &dyn VectorIndex,
    read: Option<&SerializableRelationRead>,
    columns: &[ColumnDef],
    field: &str,
    query: &[f32],
    k: usize,
) -> StorageBackendResult<PostingList> {
    search_knn_with_diagnostics(index, read, columns, field, query, k, None)
}

pub fn search_knn_with_diagnostics(
    index: &dyn VectorIndex,
    read: Option<&SerializableRelationRead>,
    columns: &[ColumnDef],
    field: &str,
    query: &[f32],
    k: usize,
    diagnostics: Option<(&crate::query::diagnostics::CapturedDiagnostics, &str)>,
) -> StorageBackendResult<PostingList> {
    VectorAccess::bind(read.filter(|_| k != 0), columns, field, None)?.search(
        index,
        field,
        query,
        k,
        diagnostics,
    )
}

#[derive(Clone)]
struct ObservedVectorIndex {
    index: Arc<dyn VectorIndex>,
    observation: VectorAccess,
}

/// The selected field owns the serializable read and its physical index owns page demand.
/// A retained snapshot keeps both bindings across execution and resumption.
#[derive(Clone)]
pub struct VectorAccess {
    participant: Option<VectorObservation>,
    activity: Option<RelationObservation>,
}

impl VectorAccess {
    pub fn bind(
        read: Option<&SerializableRelationRead>,
        columns: &[ColumnDef],
        field: &str,
        activity: Option<RelationObservation>,
    ) -> StorageBackendResult<Self> {
        let participant = read
            .map(|read| VectorObservation::bind(read, columns, field))
            .transpose()?;
        Ok(Self {
            participant,
            activity,
        })
    }

    pub fn snapshot(self, index: Arc<dyn VectorIndex>) -> Arc<dyn VectorIndex> {
        if self.participant.is_none() && self.activity.is_none() {
            return index;
        }
        Arc::new(ObservedVectorIndex {
            index,
            observation: self,
        })
    }

    /// The population includes every ordinal and observes inserts even into an empty field.
    pub fn background_moments(
        &self,
        index: &dyn VectorIndex,
        query: &[f32],
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<uqa_storage::VectorBackgroundMoments>> {
        control.check()?;
        if let Some(read) = &self.participant {
            validate_vector_values(index.dimensions(), query)?;
            read.observe()?;
        }
        index.background_moments(query, control)
    }

    /// Read ordinal zero at the selected document address, including an absent key.
    pub fn get_vector(
        &self,
        index: &dyn VectorIndex,
        document: DocId,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<BudgetedVec<f32>>> {
        let reader = index.vector_reader(control)?;
        self.observe_documents(&[document])?;
        reader.get(document, 0, control)
    }

    /// Observe the complete document once, regardless of its number of ordinals.
    pub fn document_vectors(
        &self,
        index: &dyn VectorIndex,
        document: DocId,
        control: &StorageReadControl,
    ) -> StorageBackendResult<BudgetedVec<BudgetedVec<f32>>> {
        let reader = index.vector_reader(control)?;
        self.observe_documents(&[document])?;
        reader.document(document, control)
    }

    /// Writes outside the candidate set cannot change a restricted exact search.
    pub fn search_documents(
        &self,
        index: &dyn VectorIndex,
        query: &[f32],
        k: usize,
        documents: &[DocId],
        control: &StorageReadControl,
    ) -> StorageBackendResult<PostingList> {
        if k == 0 || documents.is_empty() {
            return Ok(PostingList::new());
        }
        let reader = index.vector_reader(control)?;
        if self.participant.is_some() {
            uqa_storage::vector_index::validate_vector_values_controlled(
                index.dimensions(),
                query,
                Some(control),
            )?;
            self.observe_documents(documents)?;
        }
        reader.search_documents(query, k, documents, control)
    }

    fn observe_documents(&self, documents: &[DocId]) -> StorageBackendResult<()> {
        let Some(observer) = &self.participant else {
            return Ok(());
        };
        let mut key = BudgetedVec::new(observer.read.control.memory());
        key.extend_from_slice(&observer.upper[..observer.prefix_len])?;
        for &document in documents {
            observer.read.control.check()?;
            key.truncate(observer.prefix_len);
            append_document(&mut key, document)?;
            observer
                .read
                .context
                .observe_read(
                    SerializablePredicate::point(
                        observer.read.object,
                        SerializableKeySpace::Vectors,
                        &key,
                    ),
                    &observer.read.control,
                )
                .map_err(uqa_storage::mvcc::VersionError::into_storage_error)?;
        }
        Ok(())
    }

    pub fn search(
        &self,
        index: &dyn VectorIndex,
        field: &str,
        query: &[f32],
        k: usize,
        diagnostics: Option<(&crate::query::diagnostics::CapturedDiagnostics, &str)>,
    ) -> StorageBackendResult<PostingList> {
        let control = diagnostics.map(|(collector, _)| collector.control());
        let result = self.knn(index, query, k, control)?;
        if let Some((collector, relation)) = diagnostics {
            collector.record(
                relation,
                field,
                uqa_core::vector_execution::VectorSearchOperation::KNN { k },
                &result,
            )?;
        }
        Ok(result.postings)
    }

    fn knn(
        &self,
        index: &dyn VectorIndex,
        query: &[f32],
        k: usize,
        control: Option<&StorageReadControl>,
    ) -> StorageBackendResult<VectorQueryResult> {
        if let Some(control) = control {
            control.check()?;
        }
        if let Some(read) = self.participant.as_ref().filter(|_| k != 0) {
            validate_vector_values(index.dimensions(), query)?;
            read.observe()?;
        }
        let result = index.search_knn_with_statistics(query, k, control)?;
        self.report(&result);
        Ok(result)
    }

    fn report(&self, result: &VectorQueryResult) {
        if let (Some(activity), Some(stats)) = (&self.activity, &result.diskann) {
            activity.diskann(stats.work.pages);
        }
    }
}

#[derive(Clone)]
struct VectorObservation {
    read: SerializableRelationRead,
    upper: Arc<Budgeted<Vec<u8>>>,
    prefix_len: usize,
}

fn append_document(
    key: &mut BudgetedVec<u8>,
    document: DocId,
) -> Result<(), uqa_core::memory::MemoryError> {
    key.extend_from_slice(&document.to_be_bytes())
}

impl VectorObservation {
    fn bind(
        read: &SerializableRelationRead,
        columns: &[ColumnDef],
        field: &str,
    ) -> StorageBackendResult<Self> {
        let mut upper = field_prefix(columns, field, &read.control)?;
        let prefix_len = upper.len();
        append_document(&mut upper, DocId::MAX)?;
        let (upper, memory) = upper.into_parts();
        Ok(Self {
            read: read.clone(),
            upper: Budgeted::new(upper, memory).into_shared()?,
            prefix_len,
        })
    }

    fn observe(&self) -> StorageBackendResult<()> {
        // Exact search examines the field's candidates; ANN selection can also change when any canonical candidate changes. An empty result retains the same phantom range.
        self.read
            .context
            .observe_read(
                SerializablePredicate::range(
                    self.read.object,
                    SerializableKeySpace::Vectors,
                    Included(&self.upper[..self.prefix_len]),
                    Included(&self.upper),
                ),
                &self.read.control,
            )
            .map_err(uqa_storage::mvcc::VersionError::into_storage_error)
    }
}

impl VectorIndex for ObservedVectorIndex {
    fn background_moments(
        &self,
        query: &[f32],
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<uqa_storage::VectorBackgroundMoments>> {
        self.observation
            .background_moments(self.index.as_ref(), query, control)
    }

    fn physical_configuration(&self) -> Option<uqa_storage::VectorIndexSpec> {
        self.index.physical_configuration()
    }
    fn diskann_query_metadata(
        &self,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<uqa_storage::diskann_index::DiskANNQueryMetadata>> {
        self.index.diskann_query_metadata(control)
    }
    fn dimensions(&self) -> u32 {
        self.index.dimensions()
    }
    fn index_kind(&self) -> &'static str {
        self.index.index_kind()
    }
    fn contains_document(&self, doc_id: DocId) -> StorageBackendResult<bool> {
        self.index.contains_document(doc_id)
    }
    fn count(&self) -> StorageBackendResult<usize> {
        self.index.count()
    }
    fn search_knn(&self, query: &[f32], k: usize) -> StorageBackendResult<PostingList> {
        self.search_knn_with_statistics(query, k, None)
            .map(|result| result.postings)
    }
    fn search_threshold(&self, query: &[f32], threshold: f32) -> StorageBackendResult<PostingList> {
        self.search_threshold_with_statistics(query, threshold, None)
            .map(|result| result.postings)
    }
    fn search_knn_with_control(
        &self,
        query: &[f32],
        k: usize,
        control: &StorageReadControl,
    ) -> StorageBackendResult<PostingList> {
        self.search_knn_with_statistics(query, k, Some(control))
            .map(|result| result.postings)
    }
    fn search_threshold_with_control(
        &self,
        query: &[f32],
        threshold: f32,
        control: &StorageReadControl,
    ) -> StorageBackendResult<PostingList> {
        self.search_threshold_with_statistics(query, threshold, Some(control))
            .map(|result| result.postings)
    }
    fn search_knn_with_statistics(
        &self,
        query: &[f32],
        k: usize,
        control: Option<&StorageReadControl>,
    ) -> StorageBackendResult<VectorQueryResult> {
        self.observation.knn(self.index.as_ref(), query, k, control)
    }
    fn search_threshold_with_statistics(
        &self,
        query: &[f32],
        threshold: f32,
        control: Option<&StorageReadControl>,
    ) -> StorageBackendResult<VectorQueryResult> {
        if let Some(control) = control {
            control.check()?;
        }
        if let Some(read) = &self.observation.participant {
            validate_vector_values(self.dimensions(), query)?;
            if !threshold.is_finite() {
                return Err(StorageBackendError::Other(
                    "vector similarity threshold must be finite".into(),
                ));
            }
            read.observe()?;
        }
        let result = self
            .index
            .search_threshold_with_statistics(query, threshold, control)?;
        self.observation.report(&result);
        Ok(result)
    }
    fn snapshot(&self) -> StorageBackendResult<Arc<dyn VectorIndex>> {
        Ok(Arc::new(self.clone()))
    }
    fn diskann_read_snapshot(
        &self,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<uqa_storage::diskann_index::DiskANNReadSnapshot>> {
        self.index.diskann_read_snapshot(control)
    }
    fn vector_read_snapshot(
        &self,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<uqa_storage::vector_index::VectorReadSnapshot>> {
        self.index.vector_read_snapshot(control)
    }
    fn snapshot_with_vector_read(
        &self,
        source: uqa_storage::vector_index::VectorReadSnapshot,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<Arc<dyn VectorIndex>>> {
        Ok(self
            .index
            .snapshot_with_vector_read(source, control)?
            .map(|index| {
                Arc::new(Self {
                    index,
                    observation: self.observation.clone(),
                }) as Arc<dyn VectorIndex>
            }))
    }
    fn snapshot_with_diskann_changes(
        &self,
        changes: &uqa_storage::diskann_index::DiskANNReadChanges,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<Arc<dyn VectorIndex>>> {
        Ok(self
            .index
            .snapshot_with_diskann_changes(changes, control)?
            .map(|index| {
                Arc::new(Self {
                    index,
                    observation: self.observation.clone(),
                }) as Arc<dyn VectorIndex>
            }))
    }
    fn add(&mut self, _: DocId, _: Vec<f32>) -> StorageBackendResult<()> {
        Err(read_only())
    }
    fn add_many(&mut self, _: DocId, _: Vec<Vec<f32>>) -> StorageBackendResult<()> {
        Err(read_only())
    }
    fn delete(&mut self, _: DocId) -> StorageBackendResult<()> {
        Err(read_only())
    }
    fn clear(&mut self) -> StorageBackendResult<()> {
        Err(read_only())
    }
    fn initialize(&mut self) -> StorageBackendResult<()> {
        Err(read_only())
    }
}

fn read_only() -> StorageBackendError {
    StorageBackendError::Other("cannot write a retained serializable vector snapshot".into())
}

/// Already-evaluated canonical replacement or deletion; observation never replays an expression or index construction.
pub enum VectorChange<'a> {
    Single(&'a [f32]),
    Tensor(&'a [Vec<f32>]),
    Delete,
}

/// Record a canonical document replacement before publication. Deleting an absent candidate is not a write; nonempty replacements are write intents even when the values compare equal, as with ordinary row/index replacement.
pub fn observe_write(
    writes: &dyn SerializableWrites,
    table: &str,
    columns: &[ColumnDef],
    field: &str,
    index: &dyn VectorIndex,
    doc_id: DocId,
    change: VectorChange<'_>,
) -> Result<(), SQLError> {
    let Some(read) = SerializableRelationRead::for_mutation(writes, table)? else {
        return Ok(());
    };
    let nonempty = (|| -> StorageBackendResult<bool> {
        match change {
            VectorChange::Single(vector) => {
                validate_vector_values(index.dimensions(), vector)?;
                Ok(true)
            }
            VectorChange::Tensor(vectors) => {
                for vector in vectors {
                    read.control.check()?;
                    validate_vector_values(index.dimensions(), vector)?;
                }
                Ok(!vectors.is_empty())
            }
            VectorChange::Delete => Ok(false),
        }
    })()
    .map_err(|error| storage_error("validate serializable vector write", &error))?;
    if !nonempty
        && !index
            .contains_document(doc_id)
            .map_err(|error| storage_error("read original vector membership", &error))?
    {
        return Ok(());
    }
    let mut key = field_prefix(columns, field, &read.control)
        .map_err(|error| storage_error("bind serializable vector field", &error))?;
    append_document(&mut key, doc_id)
        .map_err(|error| storage_error("bind serializable vector candidate", &error.into()))?;
    let session = writes.serializable_session().ok_or_else(|| {
        SQLError::Internal("serializable vector writer lost its original session".into())
    })?;
    session
        .observe_serializable_write(SerializablePredicate::point(
            read.object,
            SerializableKeySpace::Vectors,
            &key,
        ))
        .map_err(|error| storage_error("observe serializable vector write", &error))
}

#[cfg(test)]
mod tests {
    use super::{field_prefix, storage_error};
    use uqa_storage::read_control::StorageReadControl;

    #[test]
    fn vector_field_addresses_preserve_incarnations_and_dynamic_name_boundaries() {
        let mut table =
            uqa_sql::test_support::builtin_table("CREATE TABLE t (v VECTOR(2))").unwrap();
        let control = StorageReadControl::with_limit(4096);
        assert!(field_prefix(&table.columns, "v", &control).is_err());
        table.columns[0].object_id = Some([1; 16]);
        let old = field_prefix(&table.columns, "v", &control).unwrap();
        table.columns[0].name = "renamed".into();
        assert_eq!(
            &*old,
            &*field_prefix(&table.columns, "renamed", &control).unwrap()
        );
        table.columns[0].object_id = Some([2; 16]);
        assert_ne!(
            &*old,
            &*field_prefix(&table.columns, "renamed", &control).unwrap()
        );
        let dynamic = field_prefix(&[], "v", &control).unwrap();
        assert_ne!(&*old, &*dynamic);
        assert_eq!(
            &*dynamic,
            &*field_prefix(&table.columns, "v", &control).unwrap()
        );
        for name in ["vv", "v\0", "v\0\0", "日本語"] {
            let other = field_prefix(&[], name, &control).unwrap();
            assert!(!other.starts_with(&dynamic));
            assert!(!dynamic.starts_with(&other));
        }
    }

    #[test]
    fn vector_field_binding_uses_the_original_allowance_and_cancellation() {
        let control = StorageReadControl::with_limit(32);
        let retained = field_prefix(&[], "vector", &control).unwrap();
        let held = control.memory().used();
        let error = field_prefix(&[], &"long".repeat(32), &control).unwrap_err();
        assert_eq!(
            storage_error("vector field", &error).sqlstate(),
            Some("53200")
        );
        assert_eq!(control.memory().used(), held);
        control.cancellation().cancel();
        let error = field_prefix(&[], "v", &control).unwrap_err();
        assert_eq!(
            storage_error("vector field", &error).sqlstate(),
            Some("57014")
        );
        drop(retained);
        assert_eq!(control.memory().used(), 0);
    }
}
