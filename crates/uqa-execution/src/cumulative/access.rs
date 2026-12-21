//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scan work belongs to the executing session. The work survives savepoint and transaction rollback.
//! The transaction boundary publishes deltas only to the object incarnation selected by the scan.

use super::{
    DatabaseStatistics, ObjectEntry, Pending, RelationObservation, SessionStatistics,
    StatisticsView,
};
use std::collections::HashMap;
use std::sync::Arc;
use uqa_core::catalog_identity::CatalogObjectIdentity;
use uqa_sql::SQLError;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AccessCounts {
    pub scans: i64,
    pub returned: i64,
    pub fetched: i64,
}

impl std::ops::AddAssign for AccessCounts {
    fn add_assign(&mut self, counts: Self) {
        self.scans += counts.scans;
        self.returned += counts.returned;
        self.fetched += counts.fetched;
    }
}

/// A sequential scan returns visible tuples before applying its predicate.
/// A simple index scan returns matching entries and fetches the corresponding heap tuples.
/// A bitmap scan reports its heap fetches on the heap because several indexes may have supplied the bitmap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccessMethod {
    Sequential,
    Index,
    BitmapHeap,
}

/// An integer primary key is bound to the table's owning constraint at
/// execution. Ordinary predicate probes already carry the catalog owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanIndex {
    PrimaryKey,
    Catalog(CatalogObjectIdentity),
}

/// How the plan obtained the rows. A direct document lookup has no SQL index.
#[derive(Clone, Debug, Default)]
pub enum ScanSource {
    Heap,
    Index {
        key: ScanIndex,
        searches: usize,
    },
    BitmapHeap(Arc<BitmapInputs>),
    #[default]
    Direct,
}

impl ScanSource {
    pub(crate) const fn tuple_scan(&self) -> uqa_storage::document_store::TupleScan {
        use uqa_storage::document_store::TupleScan;
        match self {
            Self::Heap | Self::Direct => TupleScan::Heap,
            Self::Index { .. } | Self::BitmapHeap(_) => TupleScan::Index,
        }
    }

    pub const fn index(owner: CatalogObjectIdentity) -> Self {
        Self::Index {
            key: ScanIndex::Catalog(owner),
            searches: 1,
        }
    }

    pub(crate) const fn primary_key() -> Self {
        Self::Index {
            key: ScanIndex::PrimaryKey,
            searches: 1,
        }
    }

    /// A membership scan merges the output IDs, while each distinct
    /// search, including an empty result, contributes to the index.
    pub(crate) fn merge_probe(&mut self, source: &Self) -> bool {
        match (self, source) {
            (
                Self::Index { key, searches },
                Self::Index {
                    key: other,
                    searches: count,
                },
            ) if key == other => {
                *searches += count;
                true
            }
            (Self::Direct, Self::Direct) => true,
            _ => false,
        }
    }
}

pub(super) fn relation_oid(owner: CatalogObjectIdentity) -> Result<u32, SQLError> {
    u32::try_from(owner.oid)
        .map_err(|_| SQLError::Internal("relation scan OID outside the catalog range".into()))
}

/// A bitmap carries one count per participating index, independent of how many
/// disjuncts or rows the scan visits. A declined union contributes no statistics.
#[derive(Debug, Default)]
pub struct BitmapInputs(HashMap<(u32, [u8; 16]), AccessCounts>);

impl BitmapInputs {
    pub(crate) fn include(&mut self, source: &ScanSource, entries: usize) -> Result<(), SQLError> {
        match source {
            ScanSource::Index {
                key: ScanIndex::Catalog(owner),
                searches,
            } => {
                *self
                    .0
                    .entry((relation_oid(*owner)?, owner.object_id))
                    .or_default() += AccessCounts {
                    scans: i64::try_from(*searches).expect("searches fit in a signed address"),
                    returned: i64::try_from(entries)
                        .expect("an index batch fits in a signed address"),
                    fetched: 0,
                };
            }
            ScanSource::BitmapHeap(branches) => {
                for (key, counts) in &branches.0 {
                    *self.0.entry(*key).or_default() += *counts;
                }
            }
            ScanSource::Direct
            | ScanSource::Heap
            | ScanSource::Index {
                key: ScanIndex::PrimaryKey,
                ..
            } => {}
        }
        Ok(())
    }

    pub(crate) fn source(self) -> ScanSource {
        if self.0.is_empty() {
            ScanSource::Direct
        } else {
            ScanSource::BitmapHeap(Arc::new(self))
        }
    }
}

struct Observation {
    relation: RelationObservation,
    method: AccessMethod,
    bitmap: Option<Arc<BitmapInputs>>,
    searches: i64,
}

/// A scan is charged when it first requests input. An empty scan still starts once.
#[derive(Default)]
pub struct RelationScan(Option<Observation>);

impl SessionStatistics {
    pub fn relation_scan(
        &self,
        database: &DatabaseStatistics,
        owner: CatalogObjectIdentity,
        source: ScanSource,
    ) -> Result<RelationScan, SQLError> {
        let (method, bitmap, searches) = match source {
            ScanSource::Heap => (AccessMethod::Sequential, None, 1),
            ScanSource::Index { searches, .. } => (
                AccessMethod::Index,
                None,
                i64::try_from(searches)
                    .map_err(|_| SQLError::Internal("too many index searches".into()))?,
            ),
            ScanSource::BitmapHeap(inputs) => (AccessMethod::BitmapHeap, Some(inputs), 0),
            ScanSource::Direct => return Ok(RelationScan::default()),
        };
        let relation = self.observe_relation(database, owner)?;
        if let Some(inputs) = &bitmap {
            let mut relations = database.relations.lock();
            for &(index, identity) in inputs.0.keys() {
                ObjectEntry::slot(&mut relations, index, identity);
            }
        }
        Ok(RelationScan(Some(Observation {
            relation,
            method,
            bitmap,
            searches,
        })))
    }
}

/// An input page can end at a predicate, cancellation or output error.
/// Record the prefix handed to the consumer, including the failing row,
/// without taking the session mutex while borrowing individual documents.
pub(crate) struct ScanPage<'a> {
    scan: &'a RelationScan,
    visited: usize,
}

impl ScanPage<'_> {
    pub(crate) fn visit(&mut self) {
        self.visited += 1;
    }
}

impl Drop for ScanPage<'_> {
    fn drop(&mut self) {
        self.scan.visited(self.visited);
    }
}

impl RelationScan {
    pub(crate) fn page(&self) -> ScanPage<'_> {
        ScanPage {
            scan: self,
            visited: 0,
        }
    }

    pub(crate) fn begin(&mut self) {
        if let Some(read) = &mut self.0 {
            if let Some(inputs) = read.bitmap.take() {
                let mut pending = read.relation.pending.lock();
                for (&(index, identity), counts) in &inputs.0 {
                    pending.record_access(index, identity, *counts);
                }
            } else if read.searches != 0 {
                let scans = std::mem::take(&mut read.searches);
                read.relation.record_access(AccessCounts {
                    scans,
                    ..AccessCounts::default()
                });
            }
        }
    }

    /// Count the rows seen by the scan, before applying any residual condition.
    pub(crate) fn visited(&self, rows: usize) {
        self.record_visits(rows, rows);
    }

    /// The covering index supplied the values without reading a heap tuple.
    pub(crate) fn index_only(&self, rows: usize) {
        self.record_visits(rows, 0);
    }

    fn record_visits(&self, rows: usize, fetched: usize) {
        let Some(read) = &self.0 else { return };
        let rows = i64::try_from(rows).expect("a row batch fits in a signed address");
        if rows != 0 {
            read.relation.record_access(AccessCounts {
                scans: 0,
                returned: if read.method == AccessMethod::BitmapHeap {
                    0
                } else {
                    rows
                },
                fetched: if read.method == AccessMethod::Sequential {
                    0
                } else {
                    i64::try_from(fetched).expect("a row batch fits in a signed address")
                },
            });
        }
    }
}

impl RelationObservation {
    fn record_access(&self, changes: AccessCounts) {
        self.pending
            .lock()
            .record_access(self.oid, self.identity, changes);
    }
}

impl Pending {
    fn record_access(&mut self, oid: u32, identity: [u8; 16], changes: AccessCounts) {
        if changes.scans != 0 {
            self.last_stop = None;
        }
        ObjectEntry::slot(&mut self.relations, oid, identity).access += changes;
    }
}

impl StatisticsView<'_> {
    pub(crate) fn pending_access(self, oid: u32) -> AccessCounts {
        self.session
            .pending
            .lock()
            .relations
            .get(&oid)
            .map_or_else(AccessCounts::default, |entry| entry.usage.access)
    }
}
