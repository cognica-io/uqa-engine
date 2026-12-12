//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Logical block demand observed by the storage owner. The transaction and
//! publication boundaries are shared with scan, tuple and maintenance counters.

use super::RelationObservation;
use uqa_core::vector_execution::DiskANNPageReadStats;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BlockCounts {
    pub reads: i64,
    pub read_bytes: i128,
    pub read_time: std::time::Duration,
    pub hits: i64,
    pub admissions: i64,
    pub evictions: i64,
}

impl BlockCounts {
    pub(crate) const fn fetched(self) -> i64 {
        self.reads + self.hits
    }
}

impl std::ops::AddAssign for BlockCounts {
    fn add_assign(&mut self, counts: Self) {
        self.reads += counts.reads;
        self.read_bytes += counts.read_bytes;
        self.read_time += counts.read_time;
        self.hits += counts.hits;
        self.admissions += counts.admissions;
        self.evictions += counts.evictions;
    }
}

impl RelationObservation {
    fn add(&self, counts: BlockCounts) {
        if counts.reads != 0 || counts.hits != 0 {
            self.report(|delta| delta.blocks += counts);
        }
    }

    pub(crate) fn diskann(&self, pages: DiskANNPageReadStats) {
        self.add(BlockCounts {
            read_time: pages.provider_read_time,
            admissions: i64::try_from(pages.cache_admissions).expect("admitted page count"),
            evictions: i64::try_from(pages.cache_evictions).expect("evicted page count"),
            read_bytes: i128::from(pages.provider_pages)
                * i128::try_from(uqa_storage::diskann_index::format::PAGE_BYTES)
                    .expect("page length"),
            reads: i64::try_from(pages.provider_pages)
                .expect("provider page batch fits a signed address"),
            hits: i64::try_from(pages.cache_hits).expect("cached page batch fits a signed address"),
        });
    }

    /// The shared sequence position is one allocation block. A session's local
    /// reservation can supply several values without touching it again.
    pub fn shared_position(&self) {
        self.add(BlockCounts {
            hits: 1,
            ..BlockCounts::default()
        });
    }
}
