//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Immutable catalog capture admits the shared payloads before constructing their owners.

use super::{
    cache::CatalogDerivation,
    composite_type::relations::RelationDescriptorCache,
    projection::{DependencyCatalogCache, EventDefinitions, RoutineDefinitions},
    CatalogReadGeneration, CatalogReadSnapshot, CatalogReadView,
};
use std::sync::Arc;
use uqa_core::memory::{Produced, ProductionControl};
use uqa_sql::SQLError;

impl CatalogReadView {
    pub fn new_with_control(
        snapshot: Produced<CatalogReadSnapshot>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let snapshot = snapshot.into_shared(control)?;
        Self::from_snapshot(snapshot, control.empty_reservation(), control)
    }

    fn from_snapshot(
        snapshot: Arc<Produced<CatalogReadSnapshot>>,
        memory: Option<uqa_core::memory::MemoryReservation>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        control.check()?;
        let range_descriptors = if snapshot.definitions.ranges.is_empty() {
            None
        } else {
            let memory =
                control.reserve(size_of::<Produced<super::range_type::RangeDescriptors>>())?;
            Some(Box::new(control.finish(
                super::range_type::RangeDescriptors::default(),
                memory,
            )?))
        };
        let generation = CatalogReadGeneration {
            snapshot,
            relation_descriptors: RelationDescriptorCache::default(),
            range_descriptors,
            dependencies: DependencyCatalogCache::default(),
            referrers: super::foreign_keys::Referrers::default(),
            index_relations: CatalogDerivation::default(),
            constraint_definitions: CatalogDerivation::default(),
            event_definitions: EventDefinitions::default(),
            routine_definitions: RoutineDefinitions::default(),
            alias_output: CatalogDerivation::default(),
        };
        Ok(Self::from_generation(
            control.finish(generation, memory)?.into_shared(control)?,
        ))
    }

    pub(super) fn from_generation(snapshot: Arc<Produced<CatalogReadGeneration>>) -> Self {
        Self {
            snapshot,
            graph_reads: None,
            prepared_catalog: None,
            physical_catalog: None,
            large_object_pages: None,
            sequence_positions: None,
            latest_sequence_values: None,
        }
    }

    pub fn cache_generation(&self) -> super::CachedCatalogReadGeneration {
        use super::{CachedCatalogReadGeneration, GenerationReference};
        CachedCatalogReadGeneration(
            if self.snapshot.is_controlled() || self.snapshot.graph_overlay.is_some() {
                GenerationReference::Scoped(Arc::downgrade(&self.snapshot))
            } else {
                GenerationReference::Shared(Arc::clone(&self.snapshot))
            },
        )
    }
}

mod root;
pub use root::CatalogReadRoot;
mod tables;

mod capture;
pub use capture::CatalogReadCapture;
