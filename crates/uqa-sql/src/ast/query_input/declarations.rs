//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Complete stored statements preserve declarations until their owning semantic checks.

use super::{invalid, Input, InputError, JsonToken, Native, Parts, Stored, Values};

mod base_types;
mod collations;
mod composites;
mod constraints;
mod definitions;
mod domains;
mod enums;
mod events;
mod extensions;
mod foreign;
mod foreign_wrappers;
mod identity_sequence;
mod indexes;
mod locking;
mod namespaces;
mod primitives;
mod publications;
mod ranges;
mod referenced_partition;
mod relation_hierarchy;
mod relation_lifecycle;
mod roles;
mod routine_attributes;
mod routine_security;
mod routines;
mod row_policy;
mod security_labels;
mod sequence;
mod sequence_declaration;
mod special;
mod statements;
mod statistics;
mod subscriptions;
mod table_alteration;
mod text_search;
mod type_lifecycle;
mod type_privileges;

mod api;

#[cfg(test)]
pub(super) mod tests;
