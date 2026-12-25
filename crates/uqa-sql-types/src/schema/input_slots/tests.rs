//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::{memory::MemoryBudget, CancellationToken};
#[test]
fn joined_input_indexes_borrow_payloads_and_admit_each_node_before_allocation() {
    let wide = "x".repeat(64 * 1024);
    let left = RowSchema::with_qualified_types("l", vec![wide.clone()], vec![None]);
    let right = RowSchema::with_qualified_types("r", vec![wide], vec![None]);
    let parent = MemoryBudget::new(8192);
    let sibling = parent.reserve(512).unwrap();
    let memory = parent.child(4096);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    let mut output = None;
    let allocation = allocation_counter::measure(|| {
        output = Some(InputSlots::join(&left, &right, control).unwrap());
    });
    assert!(allocation.bytes_total < 8192, "{allocation:?}");
    let input = output.unwrap();
    let Layout::Join { visible, .. } = &input.layout else {
        panic!("joined")
    };
    for ((qualifier, name), _) in visible {
        assert!(
            std::ptr::eq(name.as_ptr(), left.identities()[0].column().as_ptr())
                || std::ptr::eq(name.as_ptr(), right.identities()[0].column().as_ptr())
        );
        assert!(qualifier.is_none() || *qualifier == Some("l") || *qualifier == Some("r"));
    }
    let retained = memory.used();
    drop(input);
    assert_eq!(parent.used(), sibling.bytes());
    let limited = parent.child(retained - 1);
    assert_eq!(
        InputSlots::join(
            &left,
            &right,
            ProductionControl::new(&limited, &token, &token)
        )
        .err()
        .unwrap()
        .sqlstate(),
        Some("53200")
    );
    assert_eq!(limited.used(), 0);
    assert_eq!(parent.used(), sibling.bytes());
}
