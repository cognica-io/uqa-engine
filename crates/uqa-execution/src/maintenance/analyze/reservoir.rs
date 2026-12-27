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

pub struct ReservoirSample<'a> {
    pub stores: ProductionVec<'a, Arc<dyn DocumentStore>>,
    selected: ProductionVec<'a, (usize, u64, DocId)>,
    pub population: u64,
}

impl ReservoirSample<'_> {
    pub fn len(&self) -> usize {
        self.selected.len()
    }
    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    /// Return the selected IDs in original heap order within this relation.
    pub fn relation_ids(&self, index: usize) -> impl Iterator<Item = DocId> + '_ {
        let start = self
            .selected
            .partition_point(|&(member, _, _)| member < index);
        self.selected[start..]
            .iter()
            .take_while(move |&&(member, _, _)| member == index)
            .map(|&(_, _, id)| id)
    }
}

pub fn sample_relations<'resource, 'source>(
    sources: impl IntoIterator<Item = StorageBackendResult<AnalyzeSource<'source>>>,
    bytes: usize,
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
        source.visit_heap_batches(bytes, cancellation, control, |ids| {
            for &id in ids {
                population = population
                    .checked_add(1)
                    .ok_or_else(|| SQLError::Internal("ANALYZE population exceeds u64".into()))?;
                if selected.len() < SAMPLE_ROWS {
                    selected.push_copy((member, population, id))?;
                    continue;
                }
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                let position = random % population;
                if position < SAMPLE_ROWS as u64 {
                    selected.as_mut_slice()[position as usize] = (member, population, id);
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
