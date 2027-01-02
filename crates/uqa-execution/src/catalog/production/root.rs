//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! One immutable catalog snapshot may serve several readers. The snapshot
//! owns its allocations, and each reader independently admits their footprint.

use super::{CatalogReadSnapshot, CatalogReadView};
use std::sync::Arc;
use uqa_core::{
    memory::{Budgeted, MemoryBudget, MemoryReservation, Produced, ProductionControl},
    RelationIdentity, ValueRetentionError,
};
use uqa_sql::SQLError;

/// Selected metadata only. Session adapters, private overlays, derived
/// descriptors and the original reader's reservations never enter this root.
#[derive(Clone)]
pub struct CatalogReadRoot {
    snapshot: Arc<Produced<CatalogReadSnapshot>>,
    bytes: usize,
}

impl CatalogReadRoot {
    pub fn snapshot(&self) -> &CatalogReadSnapshot {
        &self.snapshot
    }

    pub fn read(&self, control: &ProductionControl<'_>) -> Result<CatalogReadView, SQLError> {
        CatalogReadView::from_snapshot(self.snapshot.clone(), control.reserve(self.bytes)?, control)
    }
}

/// The first reader funds construction as it proceeds. Each admitted
/// allocation also gets a session lifetime independent of that reader.
pub(super) struct RootAdmission {
    resident: MemoryBudget,
    reader: MemoryReservation,
}

impl RootAdmission {
    pub(super) fn new(reader: &MemoryBudget) -> Self {
        Self {
            resident: MemoryBudget::new(reader.limit()),
            reader: reader.empty_reservation(),
        }
    }

    pub(super) fn admit(
        &self,
        key: Budgeted<RelationIdentity>,
        node_bytes: usize,
    ) -> Result<(Budgeted<RelationIdentity>, MemoryReservation), ValueRetentionError> {
        let resident = self.resident.reserve(key.reserved_bytes())?;
        let (key, mut admission) = key.into_parts();
        admission.grow(node_bytes)?;
        Ok((Budgeted::new(key, resident), admission))
    }

    pub(super) fn retain(&mut self, admission: MemoryReservation) {
        self.reader.absorb(admission);
    }

    pub(super) fn publish(
        mut self,
        snapshot: Produced<CatalogReadSnapshot>,
        control: &ProductionControl<'_>,
    ) -> Result<(CatalogReadView, CatalogReadRoot), SQLError> {
        let (snapshot, mut memory) = snapshot
            .into_budgeted()
            .unwrap_or_else(|_| unreachable!("controlled root"))
            .into_parts();
        memory
            .grow(size_of::<Produced<CatalogReadSnapshot>>())
            .map_err(ValueRetentionError::from)?;
        let resident = self
            .resident
            .reserve(memory.bytes())
            .map_err(ValueRetentionError::from)?;
        self.retain(memory);
        let root = CatalogReadRoot {
            snapshot: Arc::new(Budgeted::new(snapshot, resident).into()),
            bytes: self.resident.used(),
        };
        debug_assert_eq!(root.bytes, self.reader.bytes());
        let view =
            CatalogReadView::from_snapshot(root.snapshot.clone(), Some(self.reader), control)?;
        Ok((view, root))
    }
}
