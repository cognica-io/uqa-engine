//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Reusable conformance checks for third-party [`super::KeyValueStore`]
//! implementations.
//!
//! Run these functions only against fresh, disposable stores. They mutate and
//! clean a reserved binary prefix but deliberately exercise real commits,
//! rollbacks, batches, cursors, and savepoints.

use super::KeyValueStore;
use crate::{StorageBackendError, StorageBackendResult};

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod backup_validation;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub use backup_validation::verify_backup_validation_continuation;
mod backup_views;
pub use backup_views::verify_backup_view_queries;
mod backup_metadata;
pub use backup_metadata::verify_backup_metadata_values;
mod catalog_analyzer_input;
pub use catalog_analyzer_input::verify_catalog_analyzer_input;
mod catalog_graph_names;
mod catalog_index_input;
pub use catalog_graph_names::verify_catalog_graph_name_input;
mod catalog_sequence_input;
pub use catalog_sequence_input::verify_catalog_sequence_input;
mod catalog_schema_input;
pub use catalog_schema_input::verify_catalog_schema_input;
mod catalog_statistics_input;
pub use catalog_statistics_input::verify_catalog_statistics_input;
mod model_records;
pub use model_records::{verify_model_records, verify_model_reopen};
mod catalog_revisions;
mod catalog_table_input;
mod catalog_text_input;
pub use catalog_index_input::{verify_catalog_index_input, verify_catalog_index_load};
pub use catalog_table_input::{verify_catalog_table_input, verify_catalog_table_load};
pub use catalog_text_input::verify_catalog_text_input;
mod foreign_servers;
pub use catalog_revisions::verify_catalog_record_revisions;
mod key_mapping;
mod metadata_input;
mod metadata_reads;
mod path_index_owners;
pub use path_index_owners::verify_controlled_path_index_owner_reads;
mod table_metadata;
pub use foreign_servers::{verify_foreign_server_reopen, verify_foreign_server_rows};
pub use key_mapping::verify_integer_key_mapping_input;
pub use metadata_input::verify_controlled_metadata_reads;
pub use metadata_reads::verify_catalog_metadata_visits;
pub use table_metadata::verify_table_metadata_input;
mod fixed_catalog_reads;
pub use fixed_catalog_reads::verify_catalog_read_boundaries;
mod document_maximum;
mod documents;
pub use document_maximum::verify_document_maximum_input;
pub use documents::{verify_document_ownership, verify_document_reopen};
mod projections;
pub use projections::{verify_document_projections, verify_document_projections_reopen};
mod commands;
pub use commands::{verify_command_refresh, verify_command_refresh_reopen};
mod sequences;
pub use sequences::{verify_sequence_concurrency, verify_sequence_reopen};
mod graph;
pub use graph::{verify_graph_cache_concurrency, verify_graph_cache_reopen};
mod graph_retry;
pub use graph_retry::verify_graph_admission_retry;
mod compound;
pub use compound::{verify_compound_concurrency, verify_compound_mutations};
mod mutation_revisions;
pub use mutation_revisions::{verify_mutation_revision_concurrency, verify_mutation_revisions};
mod origins;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod process;
pub use origins::verify_diskann_canonical_reclamation;
pub use origins::verify_diskann_publication_ownership;
pub use origins::verify_diskann_runtime_adoption_conflicts;
pub use origins::verify_diskann_selected_corruption;
pub use origins::verify_vector_field_guard_attempts;
pub use origins::verify_vector_field_guard_reclamation;
#[cfg(feature = "test-support")]
pub use origins::CommitFaults;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub use origins::{
    diskann_rebuild_until_process_loss, kill_diskann_publication_owner,
    verify_diskann_recovered_publication,
};
pub use origins::{
    diskann_restore_records, verify_diskann_restore_source, verify_diskann_restored,
    verify_diskann_restored_rebuild, verify_diskann_restored_writes, DiskANNRestoreRecords,
};
pub use origins::{
    diskann_runtime_fixture_options, verify_diskann_runtime_lifecycle,
    verify_diskann_runtime_reclaimed_reopen, verify_diskann_runtime_reclamation,
    verify_diskann_runtime_reopen, verify_diskann_runtime_retirement,
    verify_diskann_runtime_retirement_reopen, verify_diskann_vector_statistics,
};
pub use origins::{
    seed_diskann_population_upgrade, verify_diskann_population_late_publication,
    verify_diskann_population_lifetimes, verify_diskann_population_upgrade,
    verify_diskann_population_upgrade_reopen, verify_diskann_population_writers,
};
pub use origins::{
    verify_diskann_canonical_origins, verify_diskann_canonical_reopen,
    verify_diskann_catalog_binding, verify_diskann_catalog_identity,
    verify_diskann_catalog_identity_reopen, verify_diskann_publication,
    verify_diskann_publication_reopen, verify_mutation_origins,
};
pub use origins::{verify_diskann_live_reopen, verify_diskann_live_writes};
pub use origins::{verify_diskann_maintenance_reopen, verify_diskann_maintenance_source};
pub use origins::{verify_diskann_pruning, verify_diskann_pruning_reopen};
pub use origins::{verify_diskann_query_reopen, verify_diskann_query_views};
pub use origins::{
    verify_diskann_resource_reopen, verify_diskann_resource_source,
    verify_diskann_transaction_spill,
};
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub use process::ProcessPeer;
mod hnsw_spill;
mod physical_vectors;
pub use hnsw_spill::{verify_hnsw_spill_lifecycle, verify_hnsw_spill_reopen};
pub use physical_vectors::{
    verify_hnsw_concurrency, verify_hnsw_reopen, verify_hnsw_undo, verify_ivf_concurrency,
    verify_ivf_reopen, verify_ivf_undo,
};
mod vector_merging;
pub use vector_merging::{
    verify_vector_document_merges, verify_vector_merge_conflicts, verify_vector_merge_reopen,
    VectorMergeKind,
};
mod vector_snapshots;
pub use vector_snapshots::{verify_exact_snapshot_concurrency, verify_vector_snapshots};
mod publication_build;
mod read_limits;
pub use super::diskann::conformance::{
    verify_diskann_build_ownership, verify_diskann_built_generation, verify_diskann_built_reopen,
    verify_diskann_generations, verify_diskann_maintenance, verify_diskann_reclamation_bounds,
    verify_diskann_reclamation_reopen, verify_diskann_recovered_records, verify_diskann_reopen,
};
pub use publication_build::{build_diskann_memory_fixture, build_diskann_publication_fixture};
pub use read_limits::verify_bounded_value_reads;
mod occurrence_accelerators;
mod occurrence_changes;
mod occurrence_merging;
mod occurrences;
pub use occurrence_accelerators::verify_occurrence_accelerators;
pub use occurrence_changes::verify_inverted_index_changes;
pub use occurrences::{
    verify_occurrence_concurrency, verify_occurrence_reopen, verify_occurrence_snapshots,
};

const PREFIX: &[u8] = b"\0uqa-key-value-conformance/v1/";

/// Encode an independently calculated vector population for a byte-exact provider comparison.
pub fn vector_sum_record(
    table: &str,
    field: &str,
    count: u64,
    coordinates: Vec<f64>,
    control: &crate::read_control::StorageReadControl,
) -> StorageBackendResult<(Vec<u8>, Vec<u8>)> {
    use crate::vector_index::{SharedUnitSum, UnitVectorSum};
    let key = super::vector_index::summary::key(table, field)?;
    let sum = SharedUnitSum::copy_from(&UnitVectorSum { coordinates, count }, control)?;
    let bytes = sum
        .encode(control)
        .map_err(crate::mvcc::VersionError::into_storage_error)?;
    Ok((key, bytes.into_parts().0))
}

/// Verify the single-session ordered Key/Value and transaction contract.
pub fn verify_store(store: &dyn KeyValueStore) -> StorageBackendResult<()> {
    store.delete_prefix(PREFIX)?;
    store.put(&key(b"2"), b"two")?;
    store.put(&key(b"1"), b"one")?;
    expect_eq(
        &store.scan_prefix(PREFIX)?,
        &vec![(key(b"1"), b"one".to_vec()), (key(b"2"), b"two".to_vec())],
        "ordered prefix scan",
    )?;
    expect_eq(
        &store.scan_prefix_keys_after(PREFIX, Some(&key(b"1")), 1)?,
        &vec![key(b"2")],
        "bounded key cursor",
    )?;

    let mut batch = store.batch();
    batch.delete(&key(b"1"))?;
    batch.put(&key(b"3"), b"three")?;
    batch.commit()?;
    expect(store.get(&key(b"1"))?.is_none(), "batch delete")?;
    expect_eq(
        &store.get(&key(b"3"))?,
        &Some(b"three".to_vec()),
        "batch put",
    )?;

    store.begin_transaction()?;
    store.put(&key(b"before-savepoint"), b"kept")?;
    store.savepoint("uqa_contract")?;
    store.put(&key(b"after-savepoint"), b"discarded")?;
    store.rollback_to_savepoint("uqa_contract")?;
    expect(
        store.get(&key(b"after-savepoint"))?.is_none(),
        "savepoint rollback",
    )?;
    store.release_savepoint("uqa_contract")?;
    store.commit_transaction()?;
    expect_eq(
        &store.get(&key(b"before-savepoint"))?,
        &Some(b"kept".to_vec()),
        "outer transaction commit",
    )?;

    store.begin_transaction()?;
    store.put(&key(b"outer-rollback"), b"discarded")?;
    store.rollback_transaction()?;
    expect(
        store.get(&key(b"outer-rollback"))?.is_none(),
        "outer transaction rollback",
    )?;

    store.begin_read_transaction()?;
    if store.put(&key(b"read-only"), b"forbidden").is_ok() {
        expect(
            store.transaction_has_written()?,
            "read-first transaction write observation",
        )?;
    }
    store.rollback_transaction()?;
    store.delete_prefix(PREFIX)?;
    Ok(())
}

/// Verify MVCC visibility between two transaction-isolated sessions sharing
/// one physical database.
pub fn verify_session_isolation(
    reader: &dyn KeyValueStore,
    writer: &dyn KeyValueStore,
) -> StorageBackendResult<()> {
    writer.delete_prefix(PREFIX)?;
    writer.put(&key(b"isolation"), b"before")?;
    reader.begin_read_transaction()?;
    expect_eq(
        &reader.get(&key(b"isolation"))?,
        &Some(b"before".to_vec()),
        "initial reader snapshot",
    )?;
    writer.put(&key(b"isolation"), b"after")?;
    expect_eq(
        &reader.get(&key(b"isolation"))?,
        &Some(b"before".to_vec()),
        "pinned reader snapshot",
    )?;
    reader.commit_transaction()?;
    expect_eq(
        &reader.get(&key(b"isolation"))?,
        &Some(b"after".to_vec()),
        "post-commit reader visibility",
    )?;
    writer.delete_prefix(PREFIX)?;
    Ok(())
}

fn key(suffix: &[u8]) -> Vec<u8> {
    let mut key = PREFIX.to_vec();
    key.extend_from_slice(suffix);
    key
}

pub(super) fn expect(condition: bool, contract: &str) -> StorageBackendResult<()> {
    if condition {
        Ok(())
    } else {
        Err(StorageBackendError::Other(format!(
            "KeyValue conformance failed: {contract}"
        )))
    }
}

pub(super) fn expect_eq<T>(actual: &T, expected: &T, contract: &str) -> StorageBackendResult<()>
where
    T: PartialEq,
{
    expect(actual == expected, contract)
}

mod vector_spill;
pub use vector_spill::verify_vector_transaction_spill;

mod catalog_foreign_table_input;
pub use catalog_foreign_table_input::verify_catalog_foreign_table_input;
