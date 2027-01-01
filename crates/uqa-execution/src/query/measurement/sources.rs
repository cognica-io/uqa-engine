//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Per-invocation scan counters shared by the plan boundary and its physical predicates.

use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
use uqa_core::memory::{Produced, ProductionControl};
use uqa_sql::{
    result::explain::{RelationScan, ScanAccess, SortMethod},
    SQLError,
};

pub struct JoinSlot {
    pub(crate) children: [usize; 2],
    pub(crate) observation: Option<ScanObservation>,
}

#[derive(Default, Debug)]
struct Observations {
    filter: AtomicBool,
    rejected: AtomicU64,
    sorted: AtomicBool,
    merged: AtomicBool,
}

/// A handle belongs to one input in one invocation, including its rescans.
#[derive(Clone, Debug)]
pub struct ScanObservation(Arc<Produced<Observations>>);

impl ScanObservation {
    pub(crate) fn new(control: &ProductionControl<'_>) -> Result<Self, SQLError> {
        Ok(Self(
            control
                .finish(Observations::default(), control.empty_reservation())?
                .into_shared(control)?,
        ))
    }

    pub(crate) fn for_scan(
        scan: &RelationScan,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>, SQLError> {
        let filtered = scan.filter.is_some()
            || (matches!(scan.access, ScanAccess::Sequential) && scan.condition.is_some());
        filtered.then(|| Self::new(control)).transpose()
    }

    pub(crate) fn filter(&self) -> Self {
        self.0.filter.store(true, Ordering::Relaxed);
        self.clone()
    }

    #[inline]
    pub(crate) fn evaluated(observation: Option<&Self>, kept: bool) -> Result<bool, SQLError> {
        if !kept {
            if let Some(observation) = observation {
                observation.reject()?;
            }
        }
        Ok(kept)
    }

    fn reject(&self) -> Result<(), SQLError> {
        self.0
            .rejected
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map(|_| ())
            .map_err(|_| SQLError::Internal("EXPLAIN filter count overflowed".into()))
    }

    pub(super) fn rejected(&self) -> Option<u64> {
        self.0
            .filter
            .load(Ordering::Relaxed)
            .then(|| self.0.rejected.load(Ordering::Relaxed))
    }

    pub(crate) fn sorted(&self, method: SortMethod) {
        self.0.sorted.store(true, Ordering::Relaxed);
        if method == SortMethod::ExternalMerge {
            self.0.merged.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn method(&self) -> Option<SortMethod> {
        self.0.sorted.load(Ordering::Relaxed).then(|| {
            if self.0.merged.load(Ordering::Relaxed) {
                SortMethod::ExternalMerge
            } else {
                SortMethod::Heap
            }
        })
    }
}
