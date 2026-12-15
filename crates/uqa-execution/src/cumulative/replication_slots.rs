//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Decoding statistics are attached to the slot's creation record. A later
//! slot with the same name must never observe counters for its predecessor.

use super::StatisticsView;
use uqa_core::LogSequenceNumber;

/// Activity emitted by a logical decoder at transaction and batch boundaries.
#[derive(Clone, Copy, Debug)]
pub enum ReplicationSlotActivity {
    /// One spill to disk, including the first spill for a transaction.
    Spill {
        bytes: u64,
        first_in_transaction: bool,
    },
    /// One batch delivered before the end of the transaction.
    Stream {
        bytes: u64,
        first_in_transaction: bool,
    },
    /// All decoded change bytes for the completed transaction.
    Transaction { bytes: u64 },
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Counts {
    pub spilled_transactions: u64,
    pub spills: u64,
    pub spilled_bytes: u64,
    pub streamed_transactions: u64,
    pub streams: u64,
    pub streamed_bytes: u64,
    pub transactions: u64,
    pub bytes: u64,
    pub reset: Option<i64>,
}

impl StatisticsView<'_> {
    pub(crate) fn slot_counts(self, creation: LogSequenceNumber) -> Counts {
        self.read(
            || {
                self.database
                    .slots
                    .lock()
                    .get(&creation)
                    .copied()
                    .unwrap_or_default()
            },
            |cache, read| *cache.slots.entry(creation).or_insert_with(read),
            |snapshot| snapshot.slots.get(&creation).copied().unwrap_or_default(),
        )
    }

    pub(crate) fn retain_slots(self, live: impl Fn(LogSequenceNumber) -> bool) {
        self.database.slots.lock().retain(|&key, _| live(key));
    }

    pub(crate) fn reset_slots(self, slots: impl Iterator<Item = LogSequenceNumber>) {
        let mut registry = self.database.slots.lock();
        let reset = Some(uqa_core::clock_timestamp_micros());
        for creation in slots {
            registry.insert(
                creation,
                Counts {
                    reset,
                    ..Counts::default()
                },
            );
        }
    }

    pub(crate) fn report_slot(self, creation: LogSequenceNumber, event: ReplicationSlotActivity) {
        self.database.report_slot(creation, event);
    }
}

impl super::DatabaseStatistics {
    pub(crate) fn report_slot(&self, creation: LogSequenceNumber, event: ReplicationSlotActivity) {
        use ReplicationSlotActivity as Event;
        let mut registry = self.slots.lock();
        let counts = registry.entry(creation).or_default();
        match event {
            Event::Spill {
                bytes,
                first_in_transaction,
            } => {
                counts.spilled_transactions = counts
                    .spilled_transactions
                    .saturating_add(u64::from(first_in_transaction));
                counts.spills = counts.spills.saturating_add(1);
                counts.spilled_bytes = counts.spilled_bytes.saturating_add(bytes);
            }
            Event::Stream {
                bytes,
                first_in_transaction,
            } => {
                counts.streamed_transactions = counts
                    .streamed_transactions
                    .saturating_add(u64::from(first_in_transaction));
                counts.streams = counts.streams.saturating_add(1);
                counts.streamed_bytes = counts.streamed_bytes.saturating_add(bytes);
            }
            Event::Transaction { bytes } => {
                counts.transactions = counts.transactions.saturating_add(1);
                counts.bytes = counts.bytes.saturating_add(bytes);
            }
        }
    }
}
