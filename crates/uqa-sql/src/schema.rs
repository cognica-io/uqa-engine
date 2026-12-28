//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL column identities, declared types, and logical slot layouts.

pub use uqa_sql_types::schema::*;
mod expressions_adapter;
pub use expressions_adapter::SetColumnCollation;
pub mod join_output;

mod declarations;
pub mod expressions;
pub use declarations::{SchemaBindingContext, SchemaExpressionCatalog};
pub mod generated;
pub mod indexes;
pub mod publications;
pub mod relation_options;
pub mod statistics;

pub mod columns;
pub mod composites;
pub mod constraints;
pub mod defaults;
pub mod domains;

pub mod dependencies;

pub mod check_inheritance;

pub mod table_creation;

pub mod inheritance;

pub mod foreign_keys;

pub mod referenced_partitions;

pub mod sequences;

pub mod constraint_metadata;

pub mod keys;

pub mod constraint_changes;

pub mod constraint_views;

pub mod table_alteration;

pub mod removal;

pub mod namespaces;
pub mod relation_alteration;
pub mod view_creation;

pub mod truncate;

pub mod type_objects;

pub mod foreign_servers;
pub mod foreign_tables;
pub mod foreign_wrappers;

pub mod retention;

mod type_lookup;
pub use type_lookup::{ColumnTypeSchema, ScalarTypeSchema};

#[cfg(test)]
mod tests;
