//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bounded sampling of row identities across the retained relations of one population.

use super::values::{AnalyzeSource, RelationSample, ROW_BATCH};
use crate::maintenance::scan::{heap_location, HeapBlockVisits};
use crate::mutation::HeapPositions;
use std::sync::Arc;
use uqa_core::{
    memory::{ProductionControl, ProductionVec},
    CancellationToken, DocId,
};
use uqa_sql::SQLError;
use uqa_storage::{DocumentStore, StorageBackendResult};

#[cfg(test)]
mod tests;

const SAMPLE_ROWS: usize = 4_096;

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

    /// Return the selected IDs in original heap order within this relation.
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
    bytes: usize,
    control: ProductionControl<'resource>,
    cancellation: &CancellationToken,
) -> Result<ReservoirSample<'resource>, SQLError> {
    let mut stores = ProductionVec::new(control);
    let mut selected = ProductionVec::new(control);
    let mut progress = ProductionVec::new(control);
    let mut population = 0_u64;
    let mut random = 0x9e37_79b9_7f4a_7c15_u64;
    for source in sources {
        let mut source = source.map_err(|error| {
            uqa_sql::catalog::errors::storage_error("ANALYZE reservoir source", &error)
        })?;
        let member = stores.len();
        // A reservoir is uniform in any stable enumeration. Sampling by ID lets
        // the store page its keys without looking up discarded versions. Block
        // progress belongs to the subsequent physical sample, not this key walk.
        progress
            .push_produced(control.finish(source.sample.take(), control.empty_reservation())?)?;
        source.visit_id_batches(ROW_BATCH, cancellation, control, |ids| {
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
    let mut remaining = selected.as_mut_slice();
    for (member, (store, report)) in stores.iter().zip(progress.iter()).enumerate() {
        let end = remaining.partition_point(|&(index, _)| index == member);
        let (rows, next) = remaining.split_at_mut(end);
        order_member(
            store.as_ref(),
            report.as_ref(),
            rows,
            bytes,
            control,
            cancellation,
        )?;
        remaining = next;
    }
    Ok(ReservoirSample {
        stores,
        selected,
        population,
    })
}

/// Restore physical order for correlation, sharing the visible positions with
/// progress reporting. At most the final sample enters the spillable sorter.
fn order_member(
    store: &dyn DocumentStore,
    report: Option<&RelationSample<'_>>,
    rows: &mut [(usize, DocId)],
    bytes: usize,
    control: ProductionControl<'_>,
    cancellation: &CancellationToken,
) -> Result<(), SQLError> {
    cancellation.check()?;
    control.check()?;
    let mut positions = (rows.len() > 1 && !store.ids_follow_tuple_order())
        .then(|| HeapPositions::new(bytes, cancellation.clone()));
    let mut visited = HeapBlockVisits::new(report.map_or(0, |sample| sample.blocks), control);
    if let Some(sample) = report {
        sample.observer.begin_relation(sample.child, sample.blocks);
    }
    for &(_, id) in rows.iter() {
        if positions.is_none() && visited.complete() {
            break;
        }
        cancellation.check()?;
        control.check()?;
        let location = if positions.is_some() || visited.needs_position() {
            heap_location(store, id)?
        } else {
            None
        };
        if let Some(order) = &mut positions {
            order.insert(id, location)?;
        }
        if let Some(sample) = report {
            if let Some(count) = visited.observe_position(location)? {
                sample.observer.visited_blocks(count);
            }
        }
    }
    if let Some(order) = positions {
        let mut slots = rows.iter_mut();
        order.visit(&mut |id| {
            let slot = slots
                .next()
                .ok_or_else(|| SQLError::Internal("extra ANALYZE sample position".into()))?;
            slot.1 = id;
            Ok(())
        })?;
        if slots.next().is_some() {
            return Err(SQLError::Internal("missing ANALYZE sample position".into()));
        }
    }
    cancellation.check()?;
    control.check()?;
    if let Some(sample) = report {
        sample.observer.end_relation(sample.child, sample.blocks);
    }
    Ok(())
}
