//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::memory::MemoryError;

#[test]
fn immutable_text_transfers_exact_buffers_and_admits_shrinking_ones() {
    let token = CancellationToken::new();
    let memory = MemoryBudget::new(32);
    let control = ProductionControl::new(&memory, &token, &token);
    let text = control.copy_text("unchanged").unwrap();
    let pointer = text.as_ptr();
    let occupied = memory.reserve(memory.available()).unwrap();
    let text = text.into_boxed_str(&control).unwrap();
    assert_eq!(pointer, text.as_ptr());
    drop((text, occupied));

    for reserve in [28, 27] {
        let mut text = ProductionString::new(control);
        text.reserve(reserve).unwrap();
        text.push_str("short").unwrap();
        let result = text.finish().unwrap().into_boxed_str(&control);
        if reserve == 28 {
            assert!(result.is_err());
        } else {
            let result = result.unwrap();
            assert_eq!(&**result, "short");
            assert_eq!(memory.used(), 5);
        }
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn shared_production_retains_payload_and_header_until_the_last_owner_drops() {
    let memory = MemoryBudget::new(4096);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    let text = control.copy_text("shared constant").unwrap();
    let payload = text.reserved_bytes();
    let shared = text.into_shared(&control).unwrap();
    assert_eq!(memory.used(), payload + size_of::<Produced<String>>());
    let copy = shared.clone();
    drop(shared);
    assert_eq!(&***copy, "shared constant");
    assert_eq!(memory.used(), payload + size_of::<Produced<String>>());
    drop(copy);
    assert_eq!(memory.used(), 0);

    let text = control.copy_text("survives failed sharing").unwrap();
    let occupied = memory.reserve(memory.available()).unwrap();
    assert!(text.into_shared(&control).is_err());
    assert_eq!(memory.used(), occupied.bytes());
    drop(occupied);
    assert_eq!(memory.used(), 0);
}

#[test]
fn impossible_ordinary_capacity_returns_an_error_without_losing_existing_values() {
    let control = ProductionControl::uncontrolled();
    let mut text = ProductionString::new(control);
    text.push_str("retained").unwrap();
    assert!(matches!(
        text.reserve(usize::MAX),
        Err(ValueRetentionError::Memory(MemoryError::Allocation(_)))
    ));
    assert_eq!(&*text, "retained");
    text.push('!').unwrap();
    assert_eq!(
        text.finish().unwrap().into_uncontrolled().unwrap(),
        "retained!"
    );
    let mut values = ProductionVec::new(control);
    values.push_copy(7_u64).unwrap();
    assert!(matches!(
        values.reserve(usize::MAX),
        Err(ValueRetentionError::Memory(MemoryError::Allocation(_)))
    ));
    values.push_copy(9).unwrap();
    assert_eq!(
        values.finish().unwrap().into_uncontrolled().unwrap(),
        [7, 9]
    );
}

#[test]
fn ordinary_and_controlled_result_handoffs_cannot_silently_change_ownership() {
    let budget = MemoryBudget::new(4096);
    let cancellation = CancellationToken::new();
    let control = ProductionControl::new(&budget, &cancellation, &cancellation);
    let produced = control.copy_text("owned payload").unwrap();
    let reserved = produced.reserved_bytes();
    let produced = produced.into_uncontrolled().unwrap_err();
    assert_eq!(budget.used(), reserved);
    assert_eq!(&*produced, "owned payload");
    let tracked = produced.into_budgeted().unwrap();
    assert_eq!(tracked.reserved_bytes(), reserved);
    drop(tracked);
    assert_eq!(budget.used(), 0);
    let plain = ProductionControl::uncontrolled()
        .copy_text("ordinary")
        .unwrap();
    let plain = plain.into_budgeted().unwrap_err();
    assert_eq!(plain.into_uncontrolled().unwrap(), "ordinary");
}

#[test]
fn output_vectors_keep_container_and_child_leases_until_handoff() {
    let budget = MemoryBudget::new(1 << 16);
    let cancellation = CancellationToken::new();
    let control = ProductionControl::new(&budget, &cancellation, &cancellation);
    let mut values = ProductionVec::new(control);
    values.reserve(2).unwrap();
    values
        .push_produced(control.copy_text("first").unwrap())
        .unwrap();
    values
        .push_produced(control.copy_text("second").unwrap())
        .unwrap();
    let output = values.finish().unwrap();
    let expected = output.capacity() * size_of::<String>()
        + output.iter().map(String::capacity).sum::<usize>();
    assert_eq!(output.reserved_bytes(), expected);
    assert_eq!(budget.used(), expected);
    drop(output);
    assert_eq!(budget.used(), 0);
    let mut scratch = ProductionVec::new(control);
    scratch.push_copy(12_u64).unwrap();
    assert_eq!(&*scratch, &[12]);
    drop(scratch);
    assert_eq!(budget.used(), 0);
}

#[test]
fn failed_child_production_preserves_existing_owners_and_releases_partial_output() {
    let budget = MemoryBudget::new(4096);
    let cancellation = CancellationToken::new();
    let control = ProductionControl::new(&budget, &cancellation, &cancellation);
    let held = control.copy_text("held").unwrap();
    let baseline = budget.used();
    {
        let mut output = ProductionString::new(control);
        output.push_str("small").unwrap();
        assert!(matches!(
            output.push_str(&"large".repeat(4096)),
            Err(ValueRetentionError::Memory(MemoryError::Limit { .. }))
        ));
    }
    assert_eq!(budget.used(), baseline);
    assert_eq!(&*held, "held");
    drop(held);
    assert_eq!(budget.used(), 0);
}

struct CancelBetweenChunks<'a>(&'a CancellationToken);
impl std::fmt::Display for CancelBetweenChunks<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("admitted first chunk")?;
        self.0.cancel();
        formatter.write_str("cancelled next chunk")
    }
}

#[test]
fn formatting_preserves_cancellation_errors_from_either_active_owner() {
    for cancel_original in [true, false] {
        let budget = MemoryBudget::new(4096);
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let token = if cancel_original {
            &original
        } else {
            &invoking
        };
        let control = ProductionControl::new(&budget, &original, &invoking);
        let result = control.format(format_args!("prefix {} suffix", CancelBetweenChunks(token)));
        assert!(matches!(result, Err(ValueRetentionError::Cancelled(_))));
        assert!(budget.peak() > 0);
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn value_copy_and_formatted_names_share_one_allowance() {
    let budget = MemoryBudget::new(8192);
    let cancellation = CancellationToken::new();
    let control = ProductionControl::new(&budget, &cancellation, &cancellation);
    let value = control.copy_value(&Value::Str("한🙂".repeat(500))).unwrap();
    let retained = budget.used();
    let name = control
        .format(format_args!("numeric({},{})[]", 12, -3))
        .unwrap();
    assert_eq!(&*name, "numeric(12,-3)[]");
    assert_eq!(budget.used(), retained + name.reserved_bytes());
    drop(name);
    assert_eq!(budget.used(), retained);
    drop(value);
    assert_eq!(budget.used(), 0);
}

struct DropBeforeLease(MemoryBudget);
impl Drop for DropBeforeLease {
    fn drop(&mut self) {
        assert_eq!(self.0.used(), 17);
    }
}

#[test]
fn cancelled_final_handoff_drops_the_value_before_releasing_its_lease() {
    let budget = MemoryBudget::new(32);
    let cancellation = CancellationToken::new();
    let control = ProductionControl::new(&budget, &cancellation, &cancellation);
    let memory = control.reserve(17).unwrap();
    cancellation.cancel();
    assert!(matches!(
        control.finish(DropBeforeLease(budget.clone()), memory),
        Err(ValueRetentionError::Cancelled(_))
    ));
    assert_eq!(budget.used(), 0);
}

#[test]
fn produced_copy_slots_can_change_without_changing_container_ownership() {
    let budget = MemoryBudget::new(4096);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let mut values = ProductionVec::new(control);
    values.push_copy(1_usize).unwrap();
    values.push_copy(2_usize).unwrap();
    let builder_memory = budget.used();
    let builder_pointer = values.as_ptr();
    values.as_mut_slice().swap(0, 1);
    assert_eq!(&*values, &[2, 1]);
    assert_eq!(values.as_ptr(), builder_pointer);
    assert_eq!(budget.used(), builder_memory);
    values.as_mut_slice().swap(0, 1);
    let mut values = values.finish().unwrap();
    let memory = values.reserved_bytes();
    let pointer = values.as_ptr();
    values.as_mut_slice().swap(0, 1);
    assert_eq!(&*values, &[2, 1]);
    assert_eq!(values.as_ptr(), pointer);
    assert_eq!(values.reserved_bytes(), memory);
    assert_eq!(budget.used(), memory);
    drop(values);
    assert_eq!(budget.used(), 0);
}

struct ObserveOwnerDrop {
    budget: MemoryBudget,
    observed: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Drop for ObserveOwnerDrop {
    fn drop(&mut self) {
        self.observed
            .store(self.budget.used(), std::sync::atomic::Ordering::Relaxed);
    }
}

#[test]
fn vector_input_owner_is_checked_before_capacity_and_dropped_before_its_lease() {
    for (source_controlled, target_controlled) in [(true, true), (true, false), (false, true)] {
        let source_budget = MemoryBudget::new(32);
        let target_budget = MemoryBudget::new(0);
        let cancellation = CancellationToken::new();
        let source = if source_controlled {
            ProductionControl::new(&source_budget, &cancellation, &cancellation)
        } else {
            ProductionControl::uncontrolled()
        };
        let target = if target_controlled {
            ProductionControl::new(&target_budget, &cancellation, &cancellation)
        } else {
            ProductionControl::uncontrolled()
        };
        let observed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(usize::MAX));
        let owner = source
            .finish(
                ObserveOwnerDrop {
                    budget: source_budget.clone(),
                    observed: observed.clone(),
                },
                source.reserve(17).unwrap(),
            )
            .unwrap();
        let expected = source_budget.used();
        let mut values = ProductionVec::new(target);
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| values.push_produced(owner)));
        assert!(result.is_err());
        assert_eq!(
            observed.load(std::sync::atomic::Ordering::Relaxed),
            expected
        );
        assert!(values.is_empty());
        assert_eq!(source_budget.used(), 0);
        assert_eq!(target_budget.used(), 0);
        assert_eq!(target_budget.peak(), 0);
    }
}

#[test]
fn external_value_handoff_retains_exposed_capacities_and_releases_on_error() {
    let budget = MemoryBudget::new(4096);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let mut text = String::with_capacity(512);
    text.push_str("external");
    let capacity = text.capacity();
    let pointer = text.as_ptr();
    let output = control.retain_external_value(Value::Str(text)).unwrap();
    assert_eq!(output.reserved_bytes(), capacity);
    assert_eq!(budget.used(), capacity);
    assert!(matches!(&*output, Value::Str(text) if text.as_ptr() == pointer));
    drop(output);
    assert_eq!(budget.used(), 0);
    let limited = MemoryBudget::new(256);
    let control = ProductionControl::new(&limited, &token, &token);
    let value = Value::List(vec![Value::Str("payload".repeat(128))]);
    assert!(control.retain_external_value(value).is_err());
    assert_eq!(limited.used(), 0);
}

#[test]
fn external_value_handoff_checks_both_cancellation_scopes() {
    let budget = MemoryBudget::new(4096);
    for cancel_original in [false, true] {
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let control = ProductionControl::new(&budget, &original, &invoking);
        if cancel_original {
            original.cancel();
        } else {
            invoking.cancel();
        }
        let result =
            control.retain_external_value(Value::List(vec![Value::Str("external".into())]));
        assert!(matches!(result, Err(ValueRetentionError::Cancelled(_))));
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn image_input_checks_both_production_owners_during_a_split_payload() {
    use crate::image_io::{ImageIoError, CHUNK};
    use std::io::Read;
    struct Source<'a> {
        cancel: &'a CancellationToken,
        bytes: &'a [u8],
    }
    impl Read for Source<'_> {
        fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
            if self.bytes.len() <= CHUNK * 2 {
                self.cancel.cancel();
            }
            self.bytes.read(output)
        }
    }
    let count = CHUNK * 2;
    let mut bytes = u64::try_from(count).unwrap().to_le_bytes().to_vec();
    bytes.resize(bytes.len() + count, 0);
    let memory = MemoryBudget::new(count);
    for cancel_owner in [true, false] {
        let owner = CancellationToken::new();
        let caller = CancellationToken::new();
        let control = ProductionControl::new(&memory, &owner, &caller);
        let mut source = Source {
            bytes: &bytes,
            cancel: if cancel_owner { &owner } else { &caller },
        };
        let decoded = control.decode_image(&mut source, async |mut input| input.bytes().await);
        assert!(matches!(decoded, Err(ImageIoError::Cancelled(_))));
        assert!(!source.bytes.is_empty());
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn production_checkpoints_retain_independent_signals_once() {
    let memory = MemoryBudget::new(0);
    let owner = CancellationToken::new();
    let reader = owner.clone();
    let shared = ProductionControl::new(&memory, &owner, &reader).capture();
    assert!(shared.control().invoking.is_none());
    reader.cancel();
    assert!(shared.control().check_cancellation().is_err());
    owner.reset();
    shared.control().check_cancellation().unwrap();

    let reader = CancellationToken::new();
    let independent = ProductionControl::new(&memory, &owner, &reader).capture();
    assert!(independent.control().invoking.is_some());
    for token in [&owner, &reader] {
        token.cancel();
        independent.control().with_limit(0, |control| {
            assert!(matches!(
                control.copy_value(&Value::Int(1)),
                Err(ValueRetentionError::Cancelled(_))
            ));
        });
        token.reset();
        independent.control().check_cancellation().unwrap();
    }
}
