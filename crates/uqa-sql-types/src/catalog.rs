//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

pub mod base_type;
pub mod extensions;
pub mod oids;
pub mod operators;
pub mod system;
pub mod type_metadata;
pub mod work;
pub use work::Work as CatalogWork;

pub const PG_CATALOG_SCHEMA: &str = "pg_catalog";
