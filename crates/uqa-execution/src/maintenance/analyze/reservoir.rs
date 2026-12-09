//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bounded sampling of row identities across the retained relations of one population.

use super::values::AnalyzeSource;
use std::sync::Arc;
use uqa_core::{
    memory::{ProductionControl, ProductionVec},
    CancellationToken, DocId,
};
use uqa_sql::SQLError;
use uqa_storage::{DocumentStore, StorageBackendResult};

const SAMPLE_ROWS: usize = 4_096;
const ID_BATCH: usize = 512;

pub struct ReservoirSample<'a> {
    pub stores: ProductionVec<'a, Arc<dyn DocumentStore>>,
    selected: ProductionVec<'a, (usize, DocId)>,
    pub population: u64,
}

impl ReservoirSample<'_> {
    pub fn len(&self) -> usize {
        self.selected.len()
    }
    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    /// Return the selected IDs in the order needed by the provider's projected reader.
    pub fn relation_ids(&self, index: usize) -> impl Iterator<Item = DocId> + '_ {
        let start = self.selected.partition_point(|&(member, _)| member < index);
        self.selected[start..]
            .iter()
            .take_while(move |&&(member, _)| member == index)
            .map(|&(_, id)| id)
    }
}

pub fn sample_relations<'resource, 'source>(
    sources: impl IntoIterator<Item = StorageBackendResult<AnalyzeSource<'source>>>,
    control: ProductionControl<'resource>,
    cancellation: &CancellationToken,
) -> Result<ReservoirSample<'resource>, SQLError> {
    let mut stores = ProductionVec::new(control);
    let mut selected = ProductionVec::new(control);
    let mut population = 0_u64;
    let mut random = 0x9e37_79b9_7f4a_7c15_u64;
    for source in sources {
        let source = source.map_err(|error| {
            uqa_sql::catalog::errors::storage_error("ANALYZE reservoir source", &error)
        })?;
        let member = stores.len();
        source.visit_id_batches(ID_BATCH, cancellation, control, |ids| {
            for &id in ids {
                population = population
                    .checked_add(1)
                    .ok_or_else(|| SQLError::Internal("ANALYZE population exceeds u64".into()))?;
                if selected.len() < SAMPLE_ROWS {
                    selected.push_copy((member, id))?;
                    continue;
                }
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                let position = random % population;
                if position < SAMPLE_ROWS as u64 {
                    selected.as_mut_slice()[position as usize] = (member, id);
                }
            }
            Ok(())
        })?;
        stores.push_produced(control.finish(source.store, control.empty_reservation())?)?;
    }
    selected.as_mut_slice().sort_unstable();
    Ok(ReservoirSample {
        stores,
        selected,
        population,
    })
}
