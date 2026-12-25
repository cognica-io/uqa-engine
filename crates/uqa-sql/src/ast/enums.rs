//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! User-defined enum declarations and their bound type references.

use serde::{Deserialize, Serialize};
pub use uqa_sql_types::ast::EnumTypeReference;
/// `CREATE TYPE name AS ENUM (...)` with labels in declaration order.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateEnum {
    /// Rendered qualified type name, resolved against the creation namespace during execution.
    pub name: String,
    pub labels: Vec<String>,
}

/// `ALTER TYPE name ADD VALUE ...` or `ALTER TYPE name RENAME VALUE ...`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlterEnum {
    pub name: String,
    pub action: AlterEnumAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AlterEnumAction {
    AddValue {
        label: String,
        if_not_exists: bool,
        neighbor: Option<EnumNeighbor>,
    },
    RenameValue {
        old: String,
        new: String,
    },
}

/// The existing label that a new label is placed before or after.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnumNeighbor {
    pub label: String,
    pub after: bool,
}
