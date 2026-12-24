//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! In-memory B-tree index for predicate scans.
//!
//! Supports the comparison-style [`Predicate`] variants (`Equals`,
//! `Between`, `GreaterThan`, ...) by walking the underlying
//! [`BTreeMap`] in key order. The result is a [`PostingList`] with
//! `score = 0.0`, leaving downstream scoring to the operator pipeline.

mod cursor;
pub use cursor::OrderedIndexCursor;
mod entries;
mod field;
mod image;
mod key;
pub use image::BTreeIndexImageBuilder;
pub mod retained;

use std::collections::BTreeMap;
use std::ops::Bound;

use uqa_core::{DocId, Payload, PostingEntry, PostingList, Predicate, Value};

fn sort_and_dedup_doc_ids(doc_ids: &mut Vec<DocId>) {
    if doc_ids.len() < 2 {
        return;
    }

    let mut min_doc_id = DocId::MAX;
    let mut max_doc_id = DocId::MIN;
    for doc_id in doc_ids.iter().copied() {
        min_doc_id = min_doc_id.min(doc_id);
        max_doc_id = max_doc_id.max(doc_id);
    }
    let dense_span = max_doc_id
        .checked_sub(min_doc_id)
        .and_then(|span| span.checked_add(1))
        .and_then(|span| usize::try_from(span).ok())
        .filter(|span| *span <= doc_ids.len().saturating_mul(8));

    let Some(span) = dense_span else {
        doc_ids.sort_unstable();
        doc_ids.dedup();
        return;
    };

    // At density >= 1/8, this bitmap is no larger than the input id
    // vector and turns comparison sorting into two linear, cache-local
    // passes. Sparse or very large id spaces stay on sort_unstable above.
    let Some(offsets) = doc_ids
        .iter()
        .map(|doc_id| usize::try_from(*doc_id - min_doc_id).ok())
        .collect::<Option<Vec<_>>>()
    else {
        doc_ids.sort_unstable();
        doc_ids.dedup();
        return;
    };
    let Ok(word_bits) = usize::try_from(u64::BITS) else {
        doc_ids.sort_unstable();
        doc_ids.dedup();
        return;
    };
    let mut words = vec![0u64; span.div_ceil(word_bits)];
    for offset in offsets {
        words[offset / word_bits] |= 1u64 << (offset % word_bits);
    }

    let mut dense_doc_ids = Vec::with_capacity(doc_ids.len());
    for (word_index, mut word) in words.into_iter().enumerate() {
        while word != 0 {
            let bit = word.trailing_zeros();
            let Some(doc_id) = u64::try_from(word_index)
                .ok()
                .and_then(|index| index.checked_mul(u64::from(u64::BITS)))
                .and_then(|offset| offset.checked_add(u64::from(bit)))
                .and_then(|offset| min_doc_id.checked_add(offset))
            else {
                doc_ids.sort_unstable();
                doc_ids.dedup();
                return;
            };
            dense_doc_ids.push(doc_id);
            word &= word - 1;
        }
    }
    *doc_ids = dense_doc_ids;
}

#[derive(Debug, Default, Clone)]
pub struct BTreeIndex {
    field: field::IndexField,
    /// `Value -> sorted, deduped Vec<DocId>`. Equal values share the
    /// same key.
    entries: entries::Entries,
}

impl BTreeIndex {
    pub fn new(field: impl Into<String>) -> Self {
        Self {
            field: field::IndexField::Native(field.into()),
            entries: entries::Entries::default(),
        }
    }

    pub fn field(&self) -> &str {
        &self.field
    }

    /// Borrow one exact bucket in increasing, unique document order.
    pub fn equality_ids(&self, value: &Value) -> &[DocId] {
        self.entries.get(value).unwrap_or(&[])
    }

    pub fn insert(&mut self, doc_id: DocId, value: Value) {
        self.entries.insert(doc_id, value);
    }

    pub fn remove(&mut self, doc_id: DocId, value: &Value) {
        self.entries.remove(doc_id, value);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    fn matching_entries<'a>(&'a self, predicate: &'a Predicate) -> entries::Iter<'a> {
        match predicate {
            Predicate::Equals(t) => match self.entries.get_key_value(t) {
                Some(entry) => Box::new(std::iter::once(entry)),
                None => Box::new(std::iter::empty()),
            },
            Predicate::GreaterThan(t) => self
                .entries
                .range((Bound::Excluded(t.clone()), Bound::Unbounded)),
            Predicate::GreaterThanOrEqual(t) => self
                .entries
                .range((Bound::Included(t.clone()), Bound::Unbounded)),
            Predicate::LessThan(t) => self
                .entries
                .range((Bound::Unbounded, Bound::Excluded(t.clone()))),
            Predicate::LessThanOrEqual(t) => self
                .entries
                .range((Bound::Unbounded, Bound::Included(t.clone()))),
            Predicate::Between { low, high } if low > high => Box::new(std::iter::empty()),
            Predicate::Between { low, high } => self
                .entries
                .range((Bound::Included(low.clone()), Bound::Included(high.clone()))),
            // What a range between such ends selects is not one interval of the map: every key is evaluated.
            Predicate::Range { low, high } if !Predicate::range_orders_as_values(low, high) => {
                self.entries.iter()
            }
            Predicate::Range { low, high } if Predicate::range_is_empty(low, high) => {
                Box::new(std::iter::empty())
            }
            Predicate::Range { low, high } => self
                .entries
                .range((low.bound().cloned(), high.bound().cloned())),
            Predicate::InSet(values) => Box::new(
                values
                    .iter()
                    .filter_map(move |v| self.entries.get_key_value(v)),
            ),
            Predicate::NotEquals(_) | Predicate::IsNull | Predicate::IsNotNull => {
                // Full scan with predicate fallback for complement-style
                // predicates. The caller is expected to combine the
                // result with a universal-set complement when more
                // appropriate.
                self.entries.iter()
            }
        }
    }

    fn entry_matches(predicate: &Predicate, value: &Value) -> bool {
        match predicate {
            Predicate::NotEquals(_) | Predicate::IsNotNull => predicate.evaluate(Some(value)),
            Predicate::Range { low, high } if !Predicate::range_orders_as_values(low, high) => {
                predicate.evaluate(Some(value))
            }
            Predicate::IsNull => false,
            _ => true,
        }
    }

    /// Return an allocation-free upper bound for the matching document
    /// cardinality. It is exact when each document occurs in one value bucket,
    /// as maintained by engine column indexes; direct callers that insert one
    /// document under several values may receive an overestimate.
    pub fn estimate_cardinality(&self, predicate: &Predicate) -> usize {
        self.matching_entries(predicate)
            .filter(|(value, _)| Self::entry_matches(predicate, value))
            .fold(0usize, |total, (_, bucket)| {
                total.saturating_add(bucket.len())
            })
    }

    /// Borrow matching identities in physical key/bucket order. A document stored under multiple keys may occur more than once; callers that need set order sort and deduplicate at their own output boundary. Returns false when the visitor stops.
    pub fn visit_matching_ids(
        &self,
        predicate: &Predicate,
        visit: &mut dyn FnMut(DocId) -> bool,
    ) -> bool {
        for (value, bucket) in self.matching_entries(predicate) {
            if Self::entry_matches(predicate, value) {
                for &id in bucket {
                    if !visit(id) {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Run `predicate` against the index, returning the matching `doc_ids`
    /// as a sorted, deduplicated [`PostingList`].
    pub fn scan(&self, predicate: &Predicate) -> PostingList {
        let range_iter = self.matching_entries(predicate);

        let mut all_ids: Vec<DocId> = Vec::new();
        for (value, bucket) in range_iter {
            if Self::entry_matches(predicate, value) {
                all_ids.extend_from_slice(bucket);
            }
        }
        sort_and_dedup_doc_ids(&mut all_ids);
        let entries = all_ids
            .into_iter()
            .map(|doc_id| PostingEntry::new(doc_id, Payload::default()))
            .collect();
        PostingList::from_sorted_unchecked(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idx_with_ints() -> BTreeIndex {
        let mut idx = BTreeIndex::new("year");
        idx.insert(1, Value::Int(2020));
        idx.insert(2, Value::Int(2022));
        idx.insert(3, Value::Int(2025));
        idx.insert(4, Value::Int(2025));
        idx.insert(5, Value::Int(2030));
        idx
    }

    fn ids(pl: &PostingList) -> Vec<DocId> {
        pl.iter().map(|e| e.doc_id).collect()
    }

    #[test]
    fn equals_returns_exact_matches() {
        let idx = idx_with_ints();
        let pl = idx.scan(&Predicate::Equals(Value::Int(2025)));
        assert_eq!(ids(&pl), vec![3, 4]);
    }

    #[test]
    fn greater_than_excludes_endpoint() {
        let idx = idx_with_ints();
        let pl = idx.scan(&Predicate::GreaterThan(Value::Int(2022)));
        assert_eq!(ids(&pl), vec![3, 4, 5]);
    }

    #[test]
    fn between_inclusive_bounds() {
        let idx = idx_with_ints();
        let pl = idx.scan(&Predicate::Between {
            low: Value::Int(2022),
            high: Value::Int(2025),
        });
        assert_eq!(ids(&pl), vec![2, 3, 4]);
    }

    #[test]
    fn reversed_between_bounds_have_empty_support_in_every_access_path() {
        let index = idx_with_ints();
        let predicate = Predicate::Between {
            low: Value::Int(2030),
            high: Value::Int(2020),
        };
        assert!(index.scan(&predicate).is_empty());
        assert_eq!(index.estimate_cardinality(&predicate), 0);
        assert!(index.visit_matching_ids(&predicate, &mut |_| {
            panic!("reversed range returned an identity")
        }));
    }

    #[test]
    fn a_range_scans_what_its_two_comparisons_have_in_common() {
        use uqa_core::RangeEnd;
        type End = fn(Value) -> RangeEnd;
        type Comparison = fn(Value) -> Predicate;
        let index = idx_with_ints();
        let lower: [(End, Comparison); 2] = [
            (RangeEnd::Inclusive, Predicate::GreaterThanOrEqual),
            (RangeEnd::Exclusive, Predicate::GreaterThan),
        ];
        let upper: [(End, Comparison); 2] = [
            (RangeEnd::Inclusive, Predicate::LessThanOrEqual),
            (RangeEnd::Exclusive, Predicate::LessThan),
        ];
        let keys = [2019, 2020, 2022, 2024, 2025, 2030, 2031];
        for (low_end, low_comparison) in lower {
            for (high_end, high_comparison) in upper {
                for low in keys {
                    for high in keys {
                        let range = Predicate::Range {
                            low: low_end(Value::Int(low)),
                            high: high_end(Value::Int(high)),
                        };
                        let above = ids(&index.scan(&low_comparison(Value::Int(low))));
                        let below = ids(&index.scan(&high_comparison(Value::Int(high))));
                        let expected: Vec<DocId> =
                            above.into_iter().filter(|id| below.contains(id)).collect();
                        assert_eq!(ids(&index.scan(&range)), expected, "{range:?}");
                        assert_eq!(index.estimate_cardinality(&range), expected.len());
                        let mut visited = Vec::new();
                        assert!(index.visit_matching_ids(&range, &mut |id| {
                            visited.push(id);
                            true
                        }));
                        visited.sort_unstable();
                        assert_eq!(visited, expected, "{range:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_range_whose_ends_order_by_kind_evaluates_every_key() {
        use uqa_core::RangeEnd;
        let fixed = |text: &str| Value::FixedChar(text.into());
        let text = |text: &str| Value::Str(text.into());
        let mut index = BTreeIndex::new("c");
        for (id, key) in [
            (1, "a    "),
            (2, "b    "),
            (3, "c    "),
            (4, "m    "),
            (5, "z    "),
        ] {
            index.insert(id, fixed(key));
        }
        // A fixed-length string compares with a string by its text, and the map places one kind before the other: the interval between such ends is not what the range selects, and can be one the map rejects.
        for (low, high) in [(fixed("b    "), text("m")), (text("b"), fixed("m    "))] {
            let range = Predicate::Range {
                low: RangeEnd::Exclusive(low),
                high: RangeEnd::Inclusive(high),
            };
            assert_eq!(ids(&index.scan(&range)), vec![3, 4], "{range:?}");
            assert_eq!(index.estimate_cardinality(&range), 2, "{range:?}");
            let mut visited = Vec::new();
            assert!(index.visit_matching_ids(&range, &mut |id| {
                visited.push(id);
                true
            }));
            assert_eq!(visited, vec![3, 4], "{range:?}");
        }
    }

    #[test]
    fn btree_identity_visits_preserve_key_order_and_stop_at_the_selected_row() {
        let mut index = BTreeIndex::new("v");
        for (id, value) in [(7, 3), (1, 9), (7, 9), (u64::MAX, 0)] {
            index.insert(id, Value::Int(value));
        }
        let mut visited = Vec::new();
        assert!(index.visit_matching_ids(&Predicate::IsNotNull, &mut |id| {
            visited.push(id);
            true
        }));
        assert_eq!(visited, [u64::MAX, 7, 1, 7]);
        visited.clear();
        assert!(
            !index.visit_matching_ids(&Predicate::GreaterThan(Value::Int(0)), &mut |id| {
                visited.push(id);
                id != 1
            })
        );
        assert_eq!(visited, [7, 1]);
    }

    #[test]
    fn remove_evicts_doc_id_and_empty_bucket() {
        let mut idx = idx_with_ints();
        idx.remove(3, &Value::Int(2025));
        let pl = idx.scan(&Predicate::Equals(Value::Int(2025)));
        assert_eq!(ids(&pl), vec![4]);
        idx.remove(4, &Value::Int(2025));
        let pl = idx.scan(&Predicate::Equals(Value::Int(2025)));
        assert!(pl.is_empty());
    }

    #[test]
    fn in_set_returns_union_of_buckets() {
        let idx = idx_with_ints();
        let mut s = std::collections::BTreeSet::new();
        s.insert(Value::Int(2020));
        s.insert(Value::Int(2030));
        let pl = idx.scan(&Predicate::InSet(s));
        assert_eq!(ids(&pl), vec![1, 5]);
    }

    #[test]
    fn dense_scan_deduplicates_docs_present_in_multiple_value_buckets() {
        let mut idx = idx_with_ints();
        idx.insert(3, Value::Int(2030));

        let pl = idx.scan(&Predicate::Between {
            low: Value::Int(2020),
            high: Value::Int(2030),
        });
        assert_eq!(ids(&pl), vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn sparse_extreme_doc_ids_fall_back_to_comparison_sort() {
        let mut doc_ids = vec![DocId::MAX, 0, 42, 0];

        sort_and_dedup_doc_ids(&mut doc_ids);

        assert_eq!(doc_ids, vec![0, 42, DocId::MAX]);
    }

    #[test]
    fn cardinality_estimate_is_exact_for_single_valued_documents() {
        let index = idx_with_ints();
        let predicate = Predicate::Between {
            low: Value::Int(2022),
            high: Value::Int(2025),
        };

        assert_eq!(
            index.estimate_cardinality(&predicate),
            index.scan(&predicate).len()
        );
    }

    #[test]
    fn cardinality_estimate_is_a_safe_upper_bound_for_duplicate_documents() {
        let mut index = idx_with_ints();
        index.insert(3, Value::Int(2030));
        let predicate = Predicate::Between {
            low: Value::Int(2020),
            high: Value::Int(2030),
        };

        assert_eq!(index.estimate_cardinality(&predicate), 6);
        assert_eq!(index.scan(&predicate).len(), 5);
    }
}
