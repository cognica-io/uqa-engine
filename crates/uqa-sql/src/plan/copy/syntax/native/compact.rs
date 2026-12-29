//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A small stored statement can use its original direct allowance. The field projections measure at most one regular work window of nodes and collection slots, and one UTF-8 chunk across all selected text.

use uqa_core::memory::ProductionString;

pub(crate) struct Window {
    slots: usize,
    depth: usize,
    maximum_depth: usize,
    bytes: usize,
    synchronous: bool,
}

impl Window {
    pub(crate) const STEPS: usize = 32;

    pub(crate) const fn new() -> Self {
        Self {
            slots: Self::STEPS,
            depth: 0,
            maximum_depth: 0,
            bytes: ProductionString::CHUNK_BYTES,
            synchronous: false,
        }
    }

    pub(crate) const fn synchronous() -> Self {
        Self {
            synchronous: true,
            ..Self::new()
        }
    }

    /// An independently iterative field checks its own budget and cancellation. A resumable reader still schedules its internal steps.
    pub(super) fn iterative_field(&mut self) -> bool {
        self.synchronous && self.slots(1)
    }

    pub(crate) fn field<T: super::Field>(&mut self, value: &T) -> bool {
        self.depth += 1;
        self.maximum_depth = self.maximum_depth.max(self.depth);
        let fits = value.fits(self);
        self.depth -= 1;
        fits
    }

    pub(super) const fn maximum_depth(&self) -> usize {
        self.maximum_depth
    }

    pub(crate) fn slots(&mut self, count: usize) -> bool {
        let Some(remaining) = self.slots.checked_sub(count) else {
            return false;
        };
        self.slots = remaining;
        true
    }

    pub(crate) fn text(&mut self, text: &str) -> bool {
        let Some(remaining) = self.bytes.checked_sub(text.len()) else {
            return false;
        };
        self.bytes = remaining;
        true
    }
}

#[test]
fn table_qualifiers_share_the_stored_text_window() {
    use crate::ast::TableQualifier;

    let prefix = TableQualifier::from("表").with_position(Some(1));
    let suffix = TableQualifier::from("a".repeat(ProductionString::CHUNK_BYTES - prefix.len()));
    let mut window = Window::new();
    assert!(window.field(&prefix));
    assert!(window.field(&suffix));
    assert!(!window.field(&prefix));
    let oversized = TableQualifier::from("a".repeat(ProductionString::CHUNK_BYTES + 1));
    assert!(!Window::new().field(&oversized));
}
