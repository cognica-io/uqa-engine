//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical schema changes and validation of stored rows.
pub(crate) mod check_rows;
pub mod columns;
pub mod ctas;
pub mod indexes;
pub mod validation;

pub mod sequences;

pub mod publication;

pub mod table_creation;

pub mod hierarchy;

pub mod keys;

pub mod constraints;

pub mod events;

pub mod table_alteration;

pub mod deletion;
pub mod removal;

pub mod relation_alteration;

pub mod view_alteration;
pub mod view_creation;
pub mod view_dependencies;

pub mod base_types;
pub mod composites;
pub mod domains;
pub mod enums;
pub mod foreign_table_alteration;
pub mod namespaces;
pub mod ranges;
pub mod shell_types;
pub mod types;

pub mod view_references;
pub mod view_removal;

pub mod truncate;

pub mod foreign_creation;

pub mod foreign_definitions;

mod foreign_objects;
pub mod foreign_removal;
pub mod foreign_server_removal;
pub mod foreign_wrapper_removal;

pub mod table_removal;
