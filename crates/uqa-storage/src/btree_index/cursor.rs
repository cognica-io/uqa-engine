//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Demand-driven scans in scalar value and identity order.

use super::{retained::OrderedRows, BTreeIndex, Bound, DocId, Value};
use crate::{read_control::StorageReadControl, StorageBackendResult};
use std::{ops::RangeBounds, sync::Arc};

/// A snapshot-bound ordered read. A short batch means the interval is exhausted.
pub trait OrderedIndexCursor: Send {
    fn next_ids(&mut self, demand: usize) -> StorageBackendResult<Vec<DocId>>;
}

impl OrderedIndexCursor for OrderedRows {
    fn next_ids(&mut self, demand: usize) -> StorageBackendResult<Vec<DocId>> {
        self.by_ref().take(demand).collect()
    }
}

struct ResidentRange {
    index: Arc<BTreeIndex>,
    bounds: (Bound<Value>, Bound<Value>),
    descending: bool,
    resume: Option<(Value, usize)>,
    exhausted: bool,
    control: StorageReadControl,
}

impl BTreeIndex {
    /// Pin the original key buckets across reads, even if the writer publishes a replacement.
    pub fn ordered_range(
        self: &Arc<Self>,
        low: Bound<&Value>,
        high: Bound<&Value>,
        descending: bool,
        control: &StorageReadControl,
    ) -> Box<dyn OrderedIndexCursor> {
        Box::new(ResidentRange {
            index: Arc::clone(self),
            bounds: (low.cloned(), high.cloned()),
            descending,
            resume: None,
            exhausted: false,
            control: control.clone(),
        })
    }
}

impl OrderedIndexCursor for ResidentRange {
    fn next_ids(&mut self, demand: usize) -> StorageBackendResult<Vec<DocId>> {
        self.control.check()?;
        if self.exhausted || demand == 0 {
            return Ok(Vec::new());
        }
        let mut result = Vec::new();
        let (mut bound, mut skip) = match &self.resume {
            Some((key, count)) => (Bound::Included(key), *count),
            None if self.descending => (self.bounds.1.as_ref(), 0),
            None => (self.bounds.0.as_ref(), 0),
        };
        while let Some((key, ids)) = self.index.entries.edge(bound, self.descending) {
            self.control.check()?;
            if !self.bounds.contains(key) {
                break;
            }
            let take = (demand - result.len()).min(ids.len() - skip);
            let used = skip + take;
            if self.descending {
                result.extend(
                    ids[ids.len() - used..ids.len() - skip]
                        .iter()
                        .rev()
                        .copied(),
                );
            } else {
                result.extend_from_slice(&ids[skip..used]);
            }
            if result.len() == demand {
                self.resume = Some((key.clone(), used));
                return Ok(result);
            }
            bound = Bound::Excluded(key);
            skip = 0;
        }
        self.exhausted = true;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::btree_index::retained::RetainedValueIndex;

    #[test]
    fn ordered_cursors_preserve_snapshot_and_seek_both_ends_of_a_tied_range() {
        let control = StorageReadControl::with_limit(1 << 20);
        let mut resident = Arc::new(BTreeIndex::new("key"));
        let mut retained = RetainedValueIndex::new(1);
        for (id, key) in [(8, 4), (3, 2), (6, 3), (1, 1), (2, 2), (9, 2)] {
            Arc::make_mut(&mut resident).insert(id, Value::Int(key));
            retained
                .replace(id, Some(&Value::Int(key)), &control)
                .unwrap();
        }
        for descending in [true, false] {
            let lower = Bound::Excluded(&Value::Int(1));
            let upper = Bound::Included(&Value::Int(3));
            let mut writer = Arc::clone(&resident);
            let mut cursor = writer.ordered_range(lower, upper, descending, &control);
            let mut spill = retained
                .ordered_range(lower, upper, descending, &control)
                .unwrap();
            Arc::make_mut(&mut writer).remove(3, &Value::Int(2));
            for reader in [cursor.as_mut(), &mut spill as &mut dyn OrderedIndexCursor] {
                let expected = if descending {
                    [6, 9, 3, 2]
                } else {
                    [2, 3, 9, 6]
                };
                assert!(reader.next_ids(0).unwrap().is_empty());
                assert_eq!(reader.next_ids(2).unwrap(), expected[..2]);
                assert_eq!(reader.next_ids(1).unwrap(), expected[2..3]);
                assert_eq!(reader.next_ids(2).unwrap(), expected[3..]);
                assert!(reader.next_ids(1).unwrap().is_empty());
            }
        }
    }
}
