//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Three-valued conjunction and disjunction for SQL quantified comparisons.

use crate::ast::Quantifier;
use std::ops::ControlFlow;

#[derive(Clone, Copy)]
pub struct QuantifiedTruth {
    quantifier: Quantifier,
    value: Option<bool>,
}

impl QuantifiedTruth {
    pub fn new(quantifier: Quantifier) -> Self {
        Self {
            quantifier,
            value: Some(quantifier == Quantifier::All),
        }
    }

    /// Stop as soon as another input cannot affect the result.
    pub fn observe(&mut self, input: Option<bool>) -> ControlFlow<()> {
        if input == Some(self.quantifier == Quantifier::Any) {
            self.value = input;
            ControlFlow::Break(())
        } else {
            if input.is_none() {
                self.value = None;
            }
            ControlFlow::Continue(())
        }
    }

    pub fn value(self) -> Option<bool> {
        self.value
    }
}
