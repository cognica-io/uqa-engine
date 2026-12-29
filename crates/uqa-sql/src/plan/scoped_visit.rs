//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Mutable plan traversal borrows lexical CTE names without copying definitions or names.

use super::{CommandPlan, SourcePlan};
use crate::SQLError;

/// Hooks receive the enclosing CTE namespace, using decoded, unqualified names. A command's own definitions are not enclosing names. Returning false leaves its children unvisited.
pub trait ScopedPlanVisitor {
    fn command(
        &mut self,
        _command: &mut CommandPlan,
        _outer: &dyn Fn(&str) -> bool,
    ) -> Result<bool, SQLError> {
        Ok(true)
    }

    fn source(
        &mut self,
        _source: &mut SourcePlan,
        _visible: &dyn Fn(&str) -> bool,
    ) -> Result<bool, SQLError> {
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
