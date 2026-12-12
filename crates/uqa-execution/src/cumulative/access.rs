//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scan work belongs to the executing session. The work survives savepoint and transaction rollback.
//! The transaction boundary publishes deltas only to the object incarnation selected by the scan.

use super::{DatabaseStatistics, ObjectEntry, Pending, SessionStatistics, StatisticsView};
use parking_lot::Mutex;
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

/// How the plan obtained the rows. A direct document lookup has no SQL index.
#[derive(Clone, Debug, Default)]
pub enum ScanSource {
    Heap,
    PrimaryKey,
    Index(CatalogObjectIdentity),
    BitmapHeap(Arc<BitmapInputs>),
    #[default]
    Direct,
}

fn relation_oid(owner: CatalogObjectIdentity) -> Result<u32, SQLError> {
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
            ScanSource::Index(owner) => {
                *self
                    .0
                    .entry((relation_oid(*owner)?, owner.object_id))
                    .or_default() += AccessCounts {
                    scans: 1,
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
            ScanSource::Direct | ScanSource::Heap | ScanSource::PrimaryKey => {}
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
    pending: Arc<Mutex<Pending>>,
    oid: u32,
    identity: [u8; 16],
    method: AccessMethod,
    bitmap: Option<Arc<BitmapInputs>>,
    started: bool,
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
        let (method, bitmap) = match source {
            ScanSource::Heap => (AccessMethod::Sequential, None),
            ScanSource::PrimaryKey | ScanSource::Index(_) => (AccessMethod::Index, None),
            ScanSource::BitmapHeap(inputs) => (AccessMethod::BitmapHeap, Some(inputs)),
            ScanSource::Direct => return Ok(RelationScan::default()),
        };
        let oid = relation_oid(owner)?;
        let mut relations = database.relations.lock();
        ObjectEntry::slot(&mut relations, oid, owner.object_id);
        if let Some(inputs) = &bitmap {
            for &(index, identity) in inputs.0.keys() {
                ObjectEntry::slot(&mut relations, index, identity);
            }
        }
        Ok(RelationScan(Some(Observation {
            pending: Arc::clone(&self.pending),
            oid,
            identity: owner.object_id,
            method,
            bitmap,
            started: false,
        })))
    }
}

impl RelationScan {
    pub(crate) fn begin(&mut self) {
        if let Some(read) = &mut self.0 {
            if !read.started {
                read.started = true;
                if let Some(inputs) = read.bitmap.take() {
                    let mut pending = read.pending.lock();
                    for (&(index, identity), counts) in &inputs.0 {
                        ObjectEntry::slot(&mut pending.relations, index, identity).access +=
                            *counts;
                    }
                } else {
                    read.record(AccessCounts {
                        scans: 1,
                        ..AccessCounts::default()
                    });
                }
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
            read.record(AccessCounts {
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

impl Observation {
    fn record(&self, changes: AccessCounts) {
        ObjectEntry::slot(&mut self.pending.lock().relations, self.oid, self.identity).access +=
            changes;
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
