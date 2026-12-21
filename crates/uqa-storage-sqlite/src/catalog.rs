//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog: schema versioning, migrations, and persisted table metadata.
//!
//! The catalog owns a single `_metadata` table that records the schema version
//! plus a `_tables` table holding per-table analyzer config and the lists
//! of FTS / vector fields registered on each table. Concrete data tables
//! (`_documents`, `_document_blobs`, `_posting_clusters`,
//! `_posting_documents`, `_vectors`, ...) are created by catalog migrations
//! before their respective stores are exposed.

use rusqlite::{params, OptionalExtension};

use crate::connection::{ManagedConnection, Result, SQLiteError};
use uqa_storage::backend::{StorageBackendError, StorageBackendResult};
use uqa_storage::catalog::{
    CatalogFacade, CatalogIndexRow, ColumnStatsInput, ColumnStatsRow, EdgeRow, ForeignServerRow,
    ForeignTableRow, GraphSnapshot, RelationIdentity, RelationKind, SchemaRow, SequenceOptions,
    SequenceReservationResult, SequenceRow, SequenceSetValueResult, TableSchema, VectorFieldSchema,
    ViewRow,
};

use super::catalog_lifecycle::{
    columns_json_references, delete_table_rows_if_exists, drop_fts_aux_tables_for_field,
    drop_fts_aux_tables_for_table, quote_sql_identifier, rename_btree_field_rows_or_keep_existing,
    rename_field_rows_or_keep_existing, rename_fts_aux_tables_for_field, renamed_columns_json,
    table_exists, update_btree_table_name_rows_if_exists, update_table_name_rows_if_exists,
};

/// Bump this every time a migration is added.
pub const CURRENT_SCHEMA_VERSION: u32 = 54;

const LEGACY_VIEWS_METADATA_KEY: &str = "sql_views_json";
const LEGACY_SEQUENCES_METADATA_KEY: &str = "sql_sequences_json";

pub struct Catalog {
    conn: ManagedConnection,
}

mod analyzers;
mod cache_revisions;
pub(crate) use cache_revisions::TABLE_DATA_SCOPE;
mod facade;
mod foreign_indexes;
mod graph;
mod graph_access;
mod migration;
mod models_scoring;
mod native;
pub(crate) use native::diskann::DiskANNCatalogBinding;
mod path_index_data;
mod role_security;
mod schema_tables;
mod sequences_views;
mod stats;

use migration::migration_relation;

#[cfg(test)]
mod tests;
