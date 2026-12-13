//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A compact log of applied replication transactions, origins and slot reservations.
//!
//! Every publication stores the checkpoint up to the preceding record and the exact
//! bytes of the new record together. Recovery replays that record once. The local LSN
//! is its end in the logical byte stream. Checkpoint compaction never renumbers bytes.

pub mod slots;

use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use uqa_core::{catalog_identity::ReplicationOriginNumber, LogSequenceNumber};

use crate::{CatalogFacade, StorageBackendError, StorageBackendResult};

const KEY: &str = "replication_origin_log";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Position {
    pub origin: ReplicationOriginNumber,
    pub remote: LogSequenceNumber,
    pub local: LogSequenceNumber,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stamp {
    pub remote: LogSequenceNumber,
    pub timestamp: i64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Change {
    Set(LogSequenceNumber),
    Finish { xid: u32, stamp: Stamp },
    Drop,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    origin: ReplicationOriginNumber,
    change: Change,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Entry {
    Origin(Record),
    Output(slots::SlotChange),
}

#[derive(Default, Debug, PartialEq, Eq, Serialize)]
pub struct ReplicationLog {
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<Box<slots::Pool>>,
    end: u64,
    // PostgreSQL allocates the first free slot and scans in slot order.
    slots: Vec<Option<Position>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Publication<'a, C> {
    #[serde(borrow)]
    record: &'a RawValue,
    checkpoint: C,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint<'a> {
    output: Option<Box<slots::Pool>>,
    end: u64,
    #[serde(borrow)]
    slots: &'a RawValue,
}

/// A backup can supply a large array of empty slots. Bound the allocation
/// as each entry is read, before building the checkpoint in memory.
struct Slots(usize);

impl<'de> serde::de::Visitor<'de> for Slots {
    type Value = Vec<Option<Position>>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "at most {} replication origin slots", self.0)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(
        self,
        mut entries: A,
    ) -> Result<Self::Value, A::Error> {
        let mut slots = Vec::new();
        while let Some(entry) = entries.next_element()? {
            if slots.len() == self.0 {
                return Err(serde::de::Error::invalid_length(slots.len() + 1, &self));
            }
            slots.push(entry);
        }
        Ok(slots)
    }
}

fn invalid(reason: impl std::fmt::Display) -> StorageBackendError {
    StorageBackendError::Other(format!("invalid replication log: {reason}"))
}

impl ReplicationLog {
    pub fn positions(&self) -> impl Iterator<Item = Position> + '_ {
        self.slots.iter().flatten().copied()
    }

    pub fn into_positions(self) -> impl Iterator<Item = Position> {
        self.slots.into_iter().flatten()
    }

    pub fn retained_bytes(&self) -> usize {
        self.slots.capacity() * size_of::<Option<Position>>()
            + self.output.as_deref().map_or(0, std::mem::size_of_val)
    }

    pub fn position(&self, id: ReplicationOriginNumber) -> Option<Position> {
        self.positions().find(|p| p.origin == id)
    }

    pub fn read(catalog: &dyn CatalogFacade, capacity: usize) -> StorageBackendResult<Self> {
        catalog.get_metadata(KEY)?.map_or_else(
            || Ok(Self::default()),
            |text| Self::recover(&text, capacity),
        )
    }

    pub fn recover(text: &str, capacity: usize) -> StorageBackendResult<Self> {
        if text.is_empty() {
            return Ok(Self::default());
        }
        let publication: Publication<'_, Checkpoint<'_>> =
            serde_json::from_str(text).map_err(invalid)?;
        let checkpoint = publication.checkpoint;
        let slots = serde_json::Deserializer::from_str(checkpoint.slots.get())
            .deserialize_seq(Slots(capacity))
            .map_err(invalid)?;
        let mut log = Self {
            end: checkpoint.end,
            slots,
            output: checkpoint.output,
        };
        if log.slots.last().is_some_and(Option::is_none) {
            return Err(invalid("invalid checkpoint extent"));
        }
        let mut seen = std::collections::BTreeSet::new();
        for position in log.positions() {
            if !seen.insert(position.origin) || position.local.0 > log.end {
                return Err(invalid("inconsistent checkpoint position"));
            }
        }
        let previous_end = log.position_at_end();
        if let Some(pool) = log.output.as_deref() {
            pool.validate(previous_end)?;
        }
        let bytes = publication.record.get();
        let entry: Entry = serde_json::from_str(bytes).map_err(invalid)?;
        log.end = log
            .end
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| invalid("local log position exhausted"))?;
        let record = match entry {
            Entry::Origin(record) => record,
            Entry::Output(change) => {
                log.replay_slot(change, previous_end)?;
                return Ok(log);
            }
        };
        match record.change {
            Change::Drop => {
                let slot = log
                    .slots
                    .iter_mut()
                    .find(|s| s.is_some_and(|p| p.origin == record.origin))
                    .ok_or_else(|| invalid("retired origin has no position"))?;
                *slot = None;
                while log.slots.last().is_some_and(Option::is_none) {
                    log.slots.pop();
                }
            }
            Change::Set(remote) => {
                if let Some(slot) = log
                    .slots
                    .iter_mut()
                    .flatten()
                    .find(|p| p.origin == record.origin)
                {
                    slot.remote = remote;
                } else {
                    let slot = Some(Position {
                        origin: record.origin,
                        remote,
                        local: LogSequenceNumber(0),
                    });
                    if let Some(free) = log.slots.iter_mut().find(|s| s.is_none()) {
                        *free = slot;
                    } else if log.slots.len() < capacity {
                        log.slots.push(slot);
                    } else {
                        return Err(invalid("origin slot limit exceeded"));
                    }
                }
            }
            Change::Finish { stamp, .. } => {
                let slot = log
                    .slots
                    .iter_mut()
                    .flatten()
                    .find(|p| p.origin == record.origin)
                    .ok_or_else(|| invalid("transaction has no origin slot"))?;
                slot.remote = slot.remote.max(stamp.remote);
                slot.local = LogSequenceNumber(log.end);
            }
        }
        Ok(log)
    }

    pub fn append(
        self,
        origin: ReplicationOriginNumber,
        change: Change,
        capacity: usize,
    ) -> StorageBackendResult<ReplicationImage> {
        self.append_entry(&Record { origin, change }, capacity)
    }

    fn append_entry(
        self,
        entry: &impl Serialize,
        capacity: usize,
    ) -> StorageBackendResult<ReplicationImage> {
        let record = serde_json::value::to_raw_value(entry).map_err(invalid)?;
        let text = serde_json::to_string(&Publication {
            checkpoint: self,
            record: &record,
        })
        .map_err(invalid)?;
        ReplicationImage::decode(text, capacity)
    }
}

/// The bytes pinned by a memory snapshot or installed atomically by the provider.
#[derive(Clone, Default)]
pub struct ReplicationImage(Arc<String>);

impl ReplicationImage {
    pub fn decode(text: String, capacity: usize) -> StorageBackendResult<Self> {
        ReplicationLog::recover(&text, capacity)?;
        Ok(Self(text.into()))
    }

    pub fn read(&self, capacity: usize) -> StorageBackendResult<ReplicationLog> {
        ReplicationLog::recover(&self.0, capacity)
    }

    pub fn publish(&self, catalog: &dyn CatalogFacade) -> StorageBackendResult<()> {
        catalog.set_metadata(KEY, &self.0)
    }
}

impl AsRef<[u8]> for ReplicationImage {
    fn as_ref(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod image {
    use super::{Arc, ReplicationImage, StorageBackendError, StorageBackendResult};
    use crate::{
        image_io::{ImageRead, ImageReader},
        read_control::StorageReadControl,
    };
    use std::io::{Cursor, Read};
    use uqa_core::{image_io::ImageDecoder, memory::Budgeted};

    struct Captured(Arc<Budgeted<ReplicationImage>>);
    impl AsRef<[u8]> for Captured {
        fn as_ref(&self) -> &[u8] {
            ReplicationImage::as_ref(&self.0)
        }
    }

    struct Reader(std::io::Chain<Cursor<[u8; 8]>, Cursor<Captured>>);
    impl ImageRead for Reader {
        fn read(&mut self, output: &mut [u8]) -> StorageBackendResult<usize> {
            self.0.read(output).map_err(|error| {
                StorageBackendError::backend("read replication origin image", error)
            })
        }
    }

    impl ReplicationImage {
        pub fn image_reader(
            captured: Arc<Budgeted<Self>>,
            control: &StorageReadControl,
        ) -> StorageBackendResult<ImageReader<'static>> {
            // Autonomous WAL records can change between two cuts with the same table generation.
            let owner = crate::memory_capture::MemoryImageOwner::from_arc(&captured.0);
            let image = Captured(captured);
            let size = (image.as_ref().len() as u64).to_le_bytes();
            ImageReader::new(Reader(Cursor::new(size).chain(Cursor::new(image))), control)
                .map(|reader| reader.with_image_owner(Some(owner)))
        }

        pub fn image_input(
            capacity: usize,
            control: &StorageReadControl,
        ) -> StorageBackendResult<ImageDecoder<Self, StorageBackendError>> {
            Ok(ImageDecoder::new(
                control.memory(),
                control.cancellation(),
                move |mut reader| async move {
                    let mut input = reader.input();
                    let image = input.text().await?;
                    input.end().await?;
                    let (text, _memory) = image.into_parts();
                    Self::decode(text, capacity)
                },
            )?)
        }
    }
}

#[cfg(test)]
mod tests;
