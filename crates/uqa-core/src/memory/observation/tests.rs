//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::CancellationToken;

#[test]
fn inline_only_sequence_buffers_are_observed_without_visiting_their_elements() {
    #[derive(Clone, Copy)]
    struct Inline(u8);
    impl ObserveAllocations for Inline {
        fn may_own_allocations() -> bool {
            false
        }
        fn observe_allocations<'a>(
            &'a self,
            _: &mut AllocationObserver<'a, '_>,
        ) -> Result<(), ValueRetentionError> {
            panic!("visited inline byte {}", self.0)
        }
    }
    let values = vec![Inline(1); 65536];
    let (usage, blocks) =
        AllocationUsage::measure_with_block_count(&values, &ProductionControl::uncontrolled())
            .unwrap();
    assert_eq!(blocks, 1);
    assert_eq!(usage.used_bytes, values.len());
    assert_eq!(usage.allocated_bytes, values.capacity());
}

#[test]
fn shared_produced_payloads_count_their_live_extents_once() {
    let budget = MemoryBudget::new(4096);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let text = control
        .copy_text("statement")
        .unwrap()
        .into_shared(&control)
        .unwrap();
    let repeated = (Arc::clone(&text), Arc::clone(&text));
    let bytes = budget.used();
    let (usage, blocks) = AllocationUsage::measure_with_block_count(&repeated, &control).unwrap();
    assert_eq!(blocks, 2);
    assert_eq!(usage.used_bytes, size_of::<Produced<String>>() + text.len());
    assert_eq!(
        usage.allocated_bytes,
        size_of::<Produced<String>>() + text.capacity()
    );
    assert_eq!(budget.used(), bytes);
    let identifier: Arc<str> = Arc::from("cursor");
    let (usage, blocks) = AllocationUsage::measure_with_block_count(
        &(Arc::clone(&identifier), Arc::clone(&identifier)),
        &control,
    )
    .unwrap();
    assert_eq!(blocks, 1);
    assert_eq!(usage.allocated_bytes, identifier.len());
    assert_eq!(usage.used_bytes, usage.allocated_bytes);
}

#[test]
fn observation_reads_live_lengths_and_capacities_without_counting_its_workspace() {
    let mut text = String::with_capacity(128);
    text.push_str("abc");
    let mut values = Vec::with_capacity(12);
    values.push(text);
    let expected = AllocationUsage {
        used_bytes: size_of::<String>() + 3,
        allocated_bytes: values.capacity() * size_of::<String>() + values[0].capacity(),
    };
    let budget = MemoryBudget::new(4096);
    let sibling = budget.reserve(1000).unwrap();
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    assert_eq!(
        AllocationUsage::measure(&values, &control).unwrap(),
        expected
    );
    assert_eq!(budget.used(), sibling.bytes());
    let (usage, blocks) = AllocationUsage::measure_with_block_count(&values, &control).unwrap();
    assert_eq!((usage, blocks), (expected, 2));
    values.clear();
    let (empty, blocks) = AllocationUsage::measure_with_block_count(&values, &control).unwrap();
    assert_eq!(blocks, 1);
    assert_eq!(empty.used_bytes, 0);
    assert_eq!(
        empty.allocated_bytes,
        values.capacity() * size_of::<String>()
    );
    values.shrink_to_fit();
    assert_eq!(
        AllocationUsage::measure_with_block_count(&values, &control).unwrap(),
        (AllocationUsage::default(), 0)
    );
    assert_eq!(budget.used(), sibling.bytes());
}

#[test]
fn shared_payload_is_attributed_once_across_owners() {
    let text = std::sync::Arc::new(String::from("shared input"));
    let second = (text.clone(), String::from("private"));
    let control = ProductionControl::uncontrolled();
    let [first, next] = AllocationUsage::measure_parts([&text, &second], &control).unwrap();
    assert_eq!(
        first,
        AllocationUsage::measure_with_block_count(&text, &control).unwrap()
    );
    assert_eq!(
        next,
        AllocationUsage::measure_with_block_count(&second.1, &control).unwrap()
    );
    assert_eq!((first.1, next.1), (2, 1));
}

#[test]
fn inline_and_spilled_small_vectors_count_their_owned_payloads() {
    let control = ProductionControl::uncontrolled();
    let mut values = smallvec::SmallVec::<[String; 2]>::new();
    values.push(String::from("abc"));
    let (inline, blocks) = AllocationUsage::measure_with_block_count(&values, &control).unwrap();
    assert_eq!(blocks, 1);
    assert_eq!(inline.used_bytes, values[0].len());
    assert_eq!(inline.allocated_bytes, values[0].capacity());
    values.reserve(8);
    assert!(values.spilled());
    let (spilled, blocks) = AllocationUsage::measure_with_block_count(&values, &control).unwrap();
    assert_eq!(blocks, 2);
    assert_eq!(spilled.used_bytes, inline.used_bytes + size_of::<String>());
    assert_eq!(
        spilled.allocated_bytes,
        inline.allocated_bytes + values.capacity() * size_of::<String>()
    );
}

#[test]
fn persistent_map_versions_attribute_their_shared_nodes_and_entries_once() {
    let budget = MemoryBudget::new(65_536);
    let mut original = crate::memory::BudgetedSharedMap::new(&budget);
    for key in ["b", "a", "c"] {
        original.try_insert(key.to_owned(), key.repeat(64)).unwrap();
    }
    let updated = original
        .with_insert("d".to_owned(), "d".repeat(128))
        .unwrap();
    let control = ProductionControl::uncontrolled();
    let (updated_alone, _) = AllocationUsage::measure_with_block_count(&updated, &control).unwrap();
    let [first, added, alias] =
        AllocationUsage::measure_parts([&original, &updated, &original], &control).unwrap();
    assert_eq!(
        first,
        AllocationUsage::measure_with_block_count(&original, &control).unwrap()
    );
    assert!(added.0.used_bytes >= 128);
    assert!(added.0.used_bytes < updated_alone.used_bytes);
    assert_eq!(alias, (AllocationUsage::default(), 0));
}

#[test]
fn observation_rejects_workspace_and_cancellation_without_retaining_a_lease() {
    let values = vec![String::from("retained source")];
    let budget = MemoryBudget::new(0);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    assert!(matches!(
        AllocationUsage::measure(
            &values,
            &ProductionControl::new(&budget, &original, &invoking)
        ),
        Err(ValueRetentionError::Memory(_))
    ));
    assert_eq!(budget.used(), 0);
    invoking.cancel();
    assert!(matches!(
        AllocationUsage::measure(
            &values,
            &ProductionControl::new(&budget, &original, &invoking)
        ),
        Err(ValueRetentionError::Cancelled(_))
    ));
    assert_eq!(values[0], "retained source");
}

#[test]
fn observation_counts_shared_tuple_storage_once_without_reading_it() {
    let mut bytes = Vec::with_capacity(1 << 20);
    bytes.extend_from_slice(b"uninterpreted tuple");
    let (used, allocated) = (bytes.len(), bytes.capacity());
    let datum = crate::DatumValue::new(999_999, 0, bytes);
    let values = vec![crate::Value::Datum(datum); 128];
    let budget = MemoryBudget::new(4096);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let actual = AllocationUsage::measure(&values, &control).unwrap();
    assert_eq!(
        actual.used_bytes,
        values.len() * size_of::<crate::Value>() + size_of::<Vec<u8>>() + used
    );
    assert_eq!(
        actual.allocated_bytes,
        values.capacity() * size_of::<crate::Value>() + size_of::<Vec<u8>>() + allocated
    );
    assert_eq!(budget.used(), 0);
}

#[test]
fn observation_workspace_follows_depth_instead_of_sequence_width() {
    let wide = vec![String::new(); 100_000];
    let budget = MemoryBudget::new(4096);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    assert_eq!(
        AllocationUsage::measure(&wide, &control)
            .unwrap()
            .used_bytes,
        wide.len() * size_of::<String>()
    );
    assert!(budget.peak() < 4096);
    assert_eq!(budget.used(), 0);

    let fields: std::collections::BTreeMap<_, _> = (0..10_000)
        .map(|index| (index.to_string(), crate::Value::Int(index)))
        .collect();
    let key_bytes: usize = fields.keys().map(String::len).sum();
    let document = crate::Value::Map(fields);
    assert_eq!(
        AllocationUsage::measure(&document, &control)
            .unwrap()
            .used_bytes,
        key_bytes
    );
    assert!(budget.peak() < 4096);
    assert_eq!(budget.used(), 0);

    let mut deep = crate::Value::Null;
    for _ in 0..4000 {
        deep = crate::Value::List(vec![deep]);
    }
    let measured = AllocationUsage::measure(&deep, &ProductionControl::uncontrolled()).unwrap();
    assert_eq!(measured.used_bytes, 4000 * size_of::<crate::Value>());
    while let crate::Value::List(mut values) = deep {
        deep = values.pop().unwrap();
    }
}
