//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog data for a completed host base type. The owning type record
//! retains its original shell identity during completion.

pub use uqa_sql_types::catalog::base_type::*;
#[cfg(test)]
pub(crate) mod tests;
