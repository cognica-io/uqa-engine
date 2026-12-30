//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

mod asynchronous;
mod children;

#[test]
fn reservation_diagnostics_follow_the_lease_independently_of_other_allocations() {
    let scope = MemoryBudget::new(128);
    let child = scope.child(64);
    let mut lease = child.reserve(8).unwrap();
    let original = format!("{lease:#?}");
    let sibling = child.reserve(16).unwrap();
    let parent = scope.reserve(32).unwrap();
    assert_eq!(scope.used(), 56);
    assert_eq!(format!("{lease:#?}"), original);
    drop((sibling, parent));
    assert_eq!(scope.used(), 8);
    assert_eq!(scope.peak(), 56);
    assert_eq!(format!("{lease:#?}"), original);
    lease.grow(1).unwrap();
    assert_ne!(format!("{lease:#?}"), original);
}

#[test]
fn zero_byte_output_keeps_its_allowance_identity() {
    let budget = MemoryBudget::new(0);
    let control = ProductionControl::with_budget(&budget);
    let charged = control.finish((), control.empty_reservation()).unwrap();
    let ordinary = ProductionControl::uncontrolled().finish((), None).unwrap();
    assert_eq!(charged.reserved_bytes(), ordinary.reserved_bytes());
    assert!(charged.is_controlled());
    assert!(charged.is_retained_by(&budget));
    assert!(!ordinary.is_controlled());
    assert!(!ordinary.is_retained_by(&budget));
}

#[test]
fn admitted_owned_mapping_retires_input_before_allowance_on_error_and_unwind() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    struct Input {
        memory: MemoryBudget,
        observed: Arc<AtomicUsize>,
    }
    impl Drop for Input {
        fn drop(&mut self) {
            self.observed.store(self.memory.used(), Ordering::SeqCst);
        }
    }
    for outcome in ["complete", "error", "unwind"] {
        let size = size_of::<Input>();
        let memory = MemoryBudget::new(size);
        let observed = Arc::new(AtomicUsize::new(0));
        let reservation = memory.reserve(size).unwrap();
        let owner = Budgeted::new(
            Box::new(Input {
                memory: memory.clone(),
                observed: Arc::clone(&observed),
            }),
            reservation,
        );
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            owner.try_map(|input| match outcome {
                "error" => Err(()),
                "unwind" => panic!("owned mapping unwound"),
                _ => Ok(input),
            })
        }));
        assert_eq!(result.is_err(), outcome == "unwind");
        if let Ok(result) = &result {
            assert_eq!(result.is_err(), outcome == "error");
        }
        drop(result);
        assert_eq!(observed.load(Ordering::SeqCst), size, "{outcome}");
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn mutable_box_keeps_original_allowance_through_failure_unwinding_and_drop() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    struct Continuation {
        memory: MemoryBudget,
        observed: Arc<AtomicUsize>,
        value: usize,
    }
    impl Drop for Continuation {
        fn drop(&mut self) {
            self.observed.store(self.memory.used(), Ordering::SeqCst);
        }
    }
    for outcome in ["complete", "error", "unwind"] {
        let size = size_of::<Continuation>();
        let memory = MemoryBudget::new(size);
        let observed = Arc::new(AtomicUsize::new(0));
        let reservation = memory.reserve(size).unwrap();
        let owner = Budgeted::new(
            Box::new(Continuation {
                memory: memory.clone(),
                observed: Arc::clone(&observed),
                value: 0,
            }),
            reservation,
        );
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut owner = owner;
            owner.as_mut().value = 17;
            assert_eq!(owner.as_mut().value, 17);
            match outcome {
                "error" => Err(()),
                "unwind" => panic!("continuation unwound"),
                _ => Ok(()),
            }
        }));
        assert_eq!(observed.load(Ordering::SeqCst), size, "{outcome}");
        assert_eq!(memory.used(), 0);
        assert_eq!(result.is_err(), outcome == "unwind");
        if let Ok(result) = result {
            assert_eq!(result.is_err(), outcome == "error");
        }
    }
}

#[test]
fn allowance_owners_keep_one_compact_allocation_through_the_final_lease() {
    let bytes = 5 * std::mem::size_of::<usize>();
    let mut root = None;
    let root_info = allocation_counter::measure(|| root = Some(MemoryBudget::new(100)));
    assert_eq!(root_info.count_total, 1);
    assert_eq!(root_info.bytes_total, bytes as u64);
    let root = root.unwrap();
    let mut child = None;
    let child_info = allocation_counter::measure(|| child = Some(root.child(80)));
    assert_eq!(child_info.count_total, 1);
    assert_eq!(child_info.bytes_total, bytes as u64);
    let child = child.unwrap();
    let mut retained = None;
    let transfer = allocation_counter::measure(|| {
        retained = Some(child.reserve(17).unwrap());
        drop(child);
        drop(root);
    });
    assert_eq!(transfer.count_total, 0);
    assert_eq!(transfer.bytes_current, 0);
    assert_eq!(retained.as_ref().unwrap().budget().used(), 17);
    let released = allocation_counter::measure(|| drop(retained));
    assert_eq!(released.count_current, -2);
    assert_eq!(released.bytes_current, -2 * bytes as i64);
}

#[test]
fn concurrent_owners_share_one_limit_and_release_their_leases() {
    let budget = MemoryBudget::new(64);
    let ready = std::sync::Barrier::new(9);
    let release = std::sync::Barrier::new(9);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            let budget = budget.clone();
            let (ready, release) = (&ready, &release);
            scope.spawn(move || {
                let _memory = budget.reserve(8).unwrap();
                ready.wait();
                release.wait();
            });
        }
        ready.wait();
        assert_eq!(budget.used(), 64);
        assert!(matches!(
            budget.reserve(1),
            Err(MemoryError::Limit {
                required: 65,
                limit: 64
            })
        ));
        release.wait();
    });
    assert_eq!(budget.used(), 0);
    assert_eq!(budget.peak(), 64);
}

#[test]
fn vector_growth_accounts_for_both_buffers_and_preserves_failed_contents() {
    let budget = MemoryBudget::new(5);
    let mut values = BudgetedVec::new(&budget);
    values.reserve(2).unwrap();
    values.push(10u8).unwrap();
    values.push(20).unwrap();
    values.push(30).unwrap(); // Exact growth fits; the preferred doubled capacity does not.
    assert_eq!(values.capacity(), 3);
    assert_eq!(budget.used(), 3);
    assert_eq!(budget.peak(), 5);
    assert!(matches!(values.push(40), Err(MemoryError::Limit { .. })));
    assert_eq!(&*values, &[10, 20, 30]);
    assert_eq!(budget.used(), 3);
    values.clear();
    assert_eq!(budget.used(), 3);
    drop(values);
    assert_eq!(budget.used(), 0);
}

#[test]
fn wrapped_deque_retains_capacity_and_preserves_order_during_growth() {
    let budget = MemoryBudget::new(64);
    let mut values = BudgetedDeque::new(&budget);
    values.reserve(3).unwrap();
    for value in 0u8..3 {
        values.push_back(value).unwrap();
    }
    assert_eq!(values.pop_front(), Some(0));
    values.push_back(3).unwrap();
    values.push_back(4).unwrap();
    assert_eq!(
        (0..4).map(|i| values[i]).collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );
    let retained = budget.used();
    while values.pop_front().is_some() {}
    assert_eq!(budget.used(), retained);
    drop(values);
    assert_eq!(budget.used(), 0);
}

#[test]
fn deque_front_growth_and_back_removal_preserve_leases_at_a_tight_limit() {
    let budget = MemoryBudget::new(12);
    let other = budget.reserve(3).unwrap();
    let mut values = BudgetedDeque::new(&budget);
    values.reserve(4).unwrap();
    for value in 1u8..=4 {
        values.push_back(value).unwrap();
    }
    assert_eq!(values.pop_back(), Some(4));
    values.push_front(0).unwrap();
    values.push_front(9).unwrap();
    assert_eq!(
        (&values).into_iter().copied().collect::<Vec<_>>(),
        [9, 0, 1, 2, 3]
    );
    assert_eq!(values.capacity(), 5);
    assert_eq!(budget.used(), 8);
    assert_eq!(budget.peak(), 12);
    assert!(matches!(
        values.push_front(8),
        Err(MemoryError::Limit { .. })
    ));
    assert_eq!(values.iter().copied().collect::<Vec<_>>(), [9, 0, 1, 2, 3]);
    assert_eq!(values.pop_front(), Some(9));
    while values.pop_back().is_some() {}
    assert_eq!(budget.used(), 8);
    drop(values);
    assert_eq!(budget.used(), 3);
    drop(other);
    assert_eq!(budget.used(), 0);
}

#[test]
fn result_transfer_keeps_the_allowance_until_the_value_is_destroyed() {
    struct ChecksDrop(MemoryBudget);
    impl Drop for ChecksDrop {
        fn drop(&mut self) {
            assert_eq!(self.0.used(), 7);
        }
    }
    let budget = MemoryBudget::new(7);
    let mut memory = budget.reserve(4).unwrap();
    memory.absorb(budget.reserve(3).unwrap());
    let result = Budgeted::new(ChecksDrop(budget.clone()), memory);
    let (value, memory) = result.into_parts();
    assert_eq!(memory.bytes(), 7);
    drop(Budgeted::new(value, memory));
    assert_eq!(budget.used(), 0);
}

#[test]
fn overflowing_requests_fail_without_changing_existing_reservations() {
    let budget = MemoryBudget::new(usize::MAX);
    let mut memory = budget.reserve(1).unwrap();
    assert!(matches!(
        memory.grow(usize::MAX),
        Err(MemoryError::SizeOverflow)
    ));
    assert_eq!(memory.bytes(), 1);
    let mut values = BudgetedVec::<u64>::new(&budget);
    assert!(matches!(
        values.reserve(usize::MAX),
        Err(MemoryError::SizeOverflow)
    ));
    assert_eq!(budget.used(), 1);
}

#[test]
fn zero_sized_elements_need_no_buffer_reservation() {
    let budget = MemoryBudget::new(0);
    let mut values = BudgetedVec::new(&budget);
    for _ in 0..10 {
        values.push(()).unwrap();
    }
    assert_eq!(values.len(), 10);
    values.shrink_to_fit().unwrap();
    assert_eq!(values.len(), 10);
    let mut deque = BudgetedDeque::new(&budget);
    for _ in 0..10 {
        deque.push_back(()).unwrap();
    }
    assert_eq!(deque.len(), 10);
    assert_eq!(budget.peak(), 0);
}

#[test]
fn unicode_string_growth_fails_without_partial_appends() {
    let budget = MemoryBudget::new(10);
    let mut value = BudgetedString::new(&budget);
    value.push('한').unwrap();
    value.push_str("🙂").unwrap();
    assert_eq!(&*value, "한🙂");
    assert_eq!(budget.used(), 7);
    assert_eq!(budget.peak(), 10);
    assert!(matches!(value.push('A'), Err(MemoryError::Limit { .. })));
    assert_eq!(&*value, "한🙂");
    drop(value);
    assert_eq!(budget.used(), 0);
}

#[test]
fn shared_values_keep_their_payload_and_buffer_leases_until_the_last_owner() {
    let budget = MemoryBudget::new(1024);
    let mut value = BudgetedString::new(&budget);
    value.push_str("한🙂").unwrap();
    let (value, memory) = value.into_parts();
    let shared = Budgeted::new(value, memory).into_shared().unwrap();
    let retained = shared.reserved_bytes();
    assert_eq!(retained, 7 + std::mem::size_of::<Budgeted<String>>());
    let other_owner = shared.clone();
    drop(shared);
    assert_eq!(budget.used(), retained);
    assert_eq!(&***other_owner, "한🙂");
    drop(other_owner);
    assert_eq!(budget.used(), 0);
}

#[test]
fn failure_to_reserve_a_shared_payload_releases_the_consumed_value() {
    let budget = MemoryBudget::new(7);
    let mut value = BudgetedString::new(&budget);
    value.push_str("한🙂").unwrap();
    let (value, memory) = value.into_parts();
    assert!(matches!(
        Budgeted::new(value, memory).into_shared(),
        Err(MemoryError::Limit { .. })
    ));
    assert_eq!(budget.used(), 0);
}

#[test]
fn split_leases_transfer_live_allocations_without_reacquiring_a_full_allowance() {
    let budget = MemoryBudget::new(12);
    let unrelated = budget.reserve(3).unwrap();
    let mut memory = budget.reserve(9).unwrap();
    let mut first = memory.split(5);
    let second = memory.split(4);
    assert_eq!(memory.bytes(), 0);
    assert_eq!(budget.used(), 12);
    assert_eq!(budget.peak(), 12);
    drop(memory);
    assert_eq!(budget.used(), 12);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| first.split(6))).is_err());
    assert_eq!(first.bytes(), 5);
    first.absorb(second);
    assert_eq!(first.bytes(), 9);
    drop(first);
    assert_eq!(budget.used(), 3);
    drop(unrelated);
    assert_eq!(budget.used(), 0);
}

#[test]
fn restricting_live_workspace_charges_only_its_receiving_child() {
    let root = MemoryBudget::new(64);
    let workspace = root.child(64);
    let cache = workspace.child(32);
    let mut left = workspace.reserve(32).unwrap();
    let mut right = workspace.reserve(32).unwrap();
    left.restrict_to_child(&cache).unwrap();
    assert_eq!((root.used(), workspace.used(), cache.used()), (64, 64, 32));
    assert!(right.restrict_to_child(&cache).is_err());
    assert!(right.budget().shares_allowance(&workspace));
    assert_eq!((root.peak(), workspace.peak(), cache.peak()), (64, 64, 32));
    drop(left);
    right.restrict_to_child(&cache).unwrap();
    drop(right);
    assert_eq!((root.used(), workspace.used(), cache.used()), (0, 0, 0));
}
