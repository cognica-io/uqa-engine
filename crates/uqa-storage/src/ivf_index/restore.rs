//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Checked reconstruction of IVF state from canonical vectors and metadata.

use std::collections::{BTreeMap, BTreeSet};

use uqa_core::DocId;

use super::math::l2_normalize;
use super::state::{IVFData, IVFMetadataSnapshot, IVFState, StoredVector};
use crate::read_control::StorageReadControl;
use crate::vector_index::validate_vector_values;
use crate::{StorageBackendError, StorageBackendResult};

impl IVFData {
    pub fn from_persistence(
        dimensions: u32,
        nlist: usize,
        nprobe: usize,
        train_threshold: usize,
        vectors: Vec<(DocId, u32, Vec<f32>)>,
        snapshot: IVFMetadataSnapshot,
    ) -> StorageBackendResult<Self> {
        Self::restore(
            dimensions,
            nlist,
            nprobe,
            train_threshold,
            vectors,
            snapshot,
            None,
        )
    }

    pub(super) fn restore(
        dimensions: u32,
        nlist: usize,
        nprobe: usize,
        train_threshold: usize,
        vectors: Vec<(DocId, u32, Vec<f32>)>,
        snapshot: IVFMetadataSnapshot,
        control: Option<&StorageReadControl>,
    ) -> StorageBackendResult<Self> {
        super::prepare::check(control)?;
        if snapshot.vector_count != vectors.len() {
            return Err(corrupt(format!(
                "metadata vector_count {} does not match {} canonical vectors",
                snapshot.vector_count,
                vectors.len()
            )));
        }
        for centroid in &snapshot.centroids {
            super::prepare::check(control)?;
            validate_vector_values(dimensions, centroid)
                .map_err(|error| corrupt(format!("invalid centroid: {error}")))?;
        }
        if snapshot.centroids.len() > nlist {
            return Err(corrupt(format!(
                "{} centroids exceed configured nlist {nlist}",
                snapshot.centroids.len()
            )));
        }
        validate_state_shape(&snapshot)?;

        let mut assignments = BTreeMap::new();
        for (doc_id, ordinal, centroid) in &snapshot.assignments {
            super::prepare::check(control)?;
            assignments.insert((*doc_id, *ordinal), *centroid);
        }
        if assignments.len() != snapshot.assignments.len() {
            return Err(corrupt("duplicate vector assignment"));
        }
        let mut persisted = BTreeMap::new();
        let mut seen = BTreeSet::new();
        for (doc_id, ordinal, raw_vector) in vectors {
            super::prepare::check(control)?;
            validate_vector_values(dimensions, &raw_vector)
                .map_err(|error| corrupt(format!("invalid canonical vector: {error}")))?;
            if !seen.insert((doc_id, ordinal)) {
                return Err(corrupt(format!(
                    "duplicate canonical vector {doc_id}:{ordinal}"
                )));
            }
            let centroid = assignments.get(&(doc_id, ordinal)).copied();
            if let Some(centroid) = centroid {
                if centroid >= snapshot.centroids.len() {
                    return Err(corrupt(format!(
                        "vector {doc_id}:{ordinal} references missing centroid {centroid}"
                    )));
                }
            } else if snapshot.state != IVFState::Untrained {
                return Err(corrupt(format!(
                    "trained vector {doc_id}:{ordinal} has no assignment"
                )));
            }
            let mut vector = raw_vector.clone();
            let norm = l2_normalize(&mut vector);
            persisted.insert(
                (doc_id, ordinal),
                StoredVector {
                    key: (doc_id, ordinal),
                    doc_id,
                    vector_ordinal: ordinal,
                    norm,
                    raw_vector,
                    vector,
                    centroid,
                },
            );
        }
        if assignments.keys().any(|key| !seen.contains(key)) {
            return Err(corrupt("assignment references a missing canonical vector"));
        }
        validate_tensor_ordinals(&seen, control)?;
        let mut inverted_lists = vec![Vec::new(); snapshot.centroids.len()];
        let mut background = super::Background::new(snapshot.centroids.len());
        for (key, vector) in &persisted {
            super::prepare::check(control)?;
            if let Some(centroid) = vector.centroid {
                inverted_lists[centroid].push(*key);
            }
            background.insert(&vector.raw_vector, vector.centroid, &snapshot.centroids);
        }
        Ok(Self {
            dimensions,
            nlist,
            nprobe,
            train_threshold,
            state: snapshot.state,
            background,
            vectors: persisted,
            centroids: snapshot.centroids,
            inverted_lists,
            trained_size: snapshot.trained_size,
            deletes_since_train: snapshot.deletes_since_train,
            image_memory: None,
        })
    }
}

fn validate_tensor_ordinals(
    vectors: &BTreeSet<(DocId, u32)>,
    control: Option<&StorageReadControl>,
) -> StorageBackendResult<()> {
    let mut previous = None;
    for &(document, ordinal) in vectors {
        super::prepare::check(control)?;
        let expected = match previous {
            Some((prior, order)) if prior == document => u64::from(order) + 1,
            _ => 0,
        };
        if u64::from(ordinal) != expected {
            return Err(corrupt("canonical tensor has non-contiguous ordinals"));
        }
        previous = Some((document, ordinal));
    }
    Ok(())
}

fn validate_state_shape(snapshot: &IVFMetadataSnapshot) -> StorageBackendResult<()> {
    match snapshot.state {
        IVFState::Untrained => {
            if !snapshot.centroids.is_empty()
                || !snapshot.assignments.is_empty()
                || snapshot.trained_size != 0
                || snapshot.deletes_since_train != 0
            {
                return Err(corrupt("untrained metadata contains trained state"));
            }
        }
        IVFState::Trained | IVFState::Stale => {
            if snapshot.centroids.is_empty() {
                return Err(corrupt("trained metadata has no centroids"));
            }
            if snapshot.assignments.len() != snapshot.vector_count {
                return Err(corrupt(format!(
                    "{} assignments do not cover {} vectors",
                    snapshot.assignments.len(),
                    snapshot.vector_count
                )));
            }
        }
    }
    Ok(())
}

fn corrupt(message: impl std::fmt::Display) -> StorageBackendError {
    StorageBackendError::Other(format!("corrupt IVF index: {message}"))
}
