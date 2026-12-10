//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::sync::Arc;

mod corruption;
mod populations;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod recovery;
mod resources;
mod restore;

use uqa_storage::key_value::conformance::{
    verify_diskann_built_generation, verify_diskann_built_reopen, verify_diskann_canonical_origins,
    verify_diskann_canonical_reopen, verify_mutation_origins,
};
use uqa_storage::key_value::conformance::{verify_diskann_generations, verify_diskann_reopen};
use uqa_storage::KeyValueStore;

#[test]
fn vector_field_guard_reclamation_bounds_deleted_tables_and_preserves_writers() {
    use redb::ReadableDatabase;
    let directory = tempfile::tempdir().unwrap();
    let owner = crate::RedbStorage::open(directory.path().join("field-guards.redb")).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
    uqa_storage::key_value::conformance::verify_vector_field_guard_reclamation(&store).unwrap();
    let records = owner.record_store().unwrap();
    let read = records.history.database.begin_read().unwrap();
    let lower = b"\0uqa-vector-field-guards-v1\0".as_slice();
    let upper = b"\0uqa-vector-field-guards-v1\x01".as_slice();
    assert_eq!(
        read.open_table(super::super::HEADS)
            .unwrap()
            .range(lower..upper)
            .unwrap()
            .count(),
        1
    );
    assert_eq!(
        read.open_table(super::super::VERSIONS)
            .unwrap()
            .range((lower, 0)..(upper, 0))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn vector_field_guard_reclamation_preserves_original_attempts_and_rejects_stale_absence() {
    let directory = tempfile::tempdir().unwrap();
    let owner = crate::RedbStorage::open(directory.path().join("guard-attempts.redb")).unwrap();
    let records = Arc::new(owner.record_store().unwrap());
    uqa_storage::key_value::conformance::verify_vector_field_guard_attempts(records).unwrap();
}

#[test]
fn diskann_canonical_reclamation_releases_origins_and_journal_identities_without_a_graph() {
    use redb::ReadableDatabase;
    let directory = tempfile::tempdir().unwrap();
    let owner =
        crate::RedbStorage::open(directory.path().join("canonical-retention.redb")).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
    for _ in 0..3 {
        uqa_storage::key_value::conformance::verify_diskann_canonical_reclamation(&store).unwrap();
        let records = owner.record_store().unwrap();
        let read = records.history.database.begin_read().unwrap();
        assert_eq!(
            read.open_table(super::super::HEADS)
                .unwrap()
                .range(b"\0uqa-diskann-".as_slice()..b"\0uqa-diskann.".as_slice())
                .unwrap()
                .count(),
            0
        );
        assert_eq!(
            read.open_table(super::super::VERSIONS)
                .unwrap()
                .range((b"\0uqa-diskann-".as_slice(), 0)..(b"\0uqa-diskann.".as_slice(), 0))
                .unwrap()
                .count(),
            0
        );
    }
}

#[test]
fn diskann_runtime_reclamation_preserves_redb_undo_recreation_and_cold_reopen() {
    use redb::{ReadableDatabase, ReadableTable};
    use uqa_storage::key_value::conformance::{
        verify_diskann_reclamation_bounds, verify_diskann_reclamation_reopen,
        verify_diskann_runtime_reclaimed_reopen, verify_diskann_runtime_reclamation,
    };
    for private in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("reclamation.redb");
        let (generations, partial) = {
            let owner = crate::RedbStorage::open(&path).unwrap();
            let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
            let generations = verify_diskann_runtime_reclamation(&store, private).unwrap();
            let partial = verify_diskann_reclamation_bounds(&store).unwrap();
            (generations, partial)
        };
        let owner = crate::RedbStorage::open(&path).unwrap();
        let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
        verify_diskann_runtime_reclaimed_reopen(&store, generations).unwrap();
        verify_diskann_reclamation_reopen(&store, partial).unwrap();
        let records = owner.record_store().unwrap();
        let read = records.history.database.begin_read().unwrap();
        for entry in read
            .open_table(super::super::VERSIONS)
            .unwrap()
            .iter()
            .unwrap()
        {
            assert!(
                entry.unwrap().1.value().len() < 32768,
                "final-reader release reclaims large historical payloads"
            );
        }
    }
}

#[test]
fn diskann_runtime_retirement_preserves_redb_undo_recreation_and_cold_reopen() {
    use uqa_storage::key_value::conformance::{
        verify_diskann_runtime_retirement, verify_diskann_runtime_retirement_reopen,
    };
    for private in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("retirement.redb");
        let generations = {
            let owner = crate::RedbStorage::open(&path).unwrap();
            let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
            verify_diskann_runtime_retirement(&store, private).unwrap()
        };
        let owner = crate::RedbStorage::open(&path).unwrap();
        let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
        verify_diskann_runtime_retirement_reopen(&store, generations).unwrap();
    }
}

#[test]
fn diskann_runtime_adoption_rejects_redb_ordinal_gaps_and_conflicting_insertions() {
    let directory = tempfile::tempdir().unwrap();
    let owner = crate::RedbStorage::open(directory.path().join("adoption.redb")).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
    uqa_storage::key_value::conformance::verify_diskann_runtime_adoption_conflicts(&store).unwrap();
}

#[test]
fn diskann_runtime_lifecycle_preserves_redb_transactions_and_cold_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("runtime.redb");
    let generation = {
        let owner = crate::RedbStorage::open(&path).unwrap();
        let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
        uqa_storage::key_value::conformance::verify_diskann_runtime_lifecycle(&store).unwrap()
    };
    let owner = crate::RedbStorage::open(&path).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
    uqa_storage::key_value::conformance::verify_diskann_runtime_reopen(&store, generation).unwrap();
}

#[test]
fn diskann_live_writes_keep_actual_catalog_visibility_and_redb_cold_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("live.redb");
    let generation = {
        let owner = crate::RedbStorage::open(&path).unwrap();
        let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
        uqa_storage::key_value::conformance::verify_diskann_live_writes(&store).unwrap()
    };
    let owner = crate::RedbStorage::open(&path).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
    uqa_storage::key_value::conformance::verify_diskann_live_reopen(&store, generation).unwrap();
}

#[test]
fn diskann_query_views_retain_private_and_old_committed_generations_in_redb() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("query-views.redb");
    let generation = {
        let owner = crate::RedbStorage::open(&path).unwrap();
        let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
        uqa_storage::key_value::conformance::verify_diskann_query_views(&store).unwrap()
    };
    let owner = crate::RedbStorage::open(&path).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
    uqa_storage::key_value::conformance::verify_diskann_query_reopen(&store, generation).unwrap();
}

#[test]
fn diskann_publication_is_atomic_and_reopens_in_redb() {
    use uqa_storage::key_value::conformance::{
        verify_diskann_publication, verify_diskann_publication_reopen,
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("publication.redb");
    let generation = {
        let owner = crate::RedbStorage::open(&path).unwrap();
        let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
        verify_diskann_publication(&store).unwrap()
    };
    let owner = crate::RedbStorage::open(&path).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
    verify_diskann_publication_reopen(&store, generation).unwrap();
}

#[test]
fn diskann_catalog_identity_handles_survive_redb_cold_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("identity.redb");
    let generation = {
        let owner = crate::RedbStorage::open(&path).unwrap();
        let foreign = crate::RedbStorage::open(directory.path().join("foreign.redb")).unwrap();
        let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
        let other: Arc<dyn KeyValueStore> = Arc::new(foreign.store());
        uqa_storage::key_value::conformance::verify_diskann_catalog_identity(&store, &other)
            .unwrap()
    };
    let owner = crate::RedbStorage::open(&path).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
    uqa_storage::key_value::conformance::verify_diskann_catalog_identity_reopen(&store, generation)
        .unwrap();
}

#[test]
fn diskann_catalog_binding_checks_actual_redb_definitions_and_publication_races() {
    let directory = tempfile::tempdir().unwrap();
    let owner = crate::RedbStorage::open(directory.path().join("binding.redb")).unwrap();
    let foreign = crate::RedbStorage::open(directory.path().join("foreign.redb")).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
    let other: Arc<dyn KeyValueStore> = Arc::new(foreign.store());
    uqa_storage::key_value::conformance::verify_diskann_catalog_binding(&store, &other).unwrap();
}

#[test]
fn diskann_canonical_origins_and_tensors_reopen_through_redb() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("origins.redb");
    let origin = {
        let owner = crate::RedbStorage::open(&path).unwrap();
        let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
        verify_diskann_canonical_origins(&store).unwrap()
    };
    let owner = crate::RedbStorage::open(&path).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
    verify_diskann_canonical_reopen(&store, origin).unwrap();
}

#[test]
fn diskann_mutation_origins_resolve_actual_redb_receipts_and_failed_evaluation() {
    let directory = tempfile::tempdir().unwrap();
    let database =
        Arc::new(redb::Database::create(directory.path().join("lifecycle.redb")).unwrap());
    let persistence = Arc::new(super::RedbRecordStore::new(database).unwrap());
    verify_mutation_origins(persistence).unwrap();
}

#[test]
fn diskann_generations_use_shared_redb_ownership_and_cold_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("diskann.redb");
    let owner = crate::RedbStorage::open(&path).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
    let generation = verify_diskann_generations(&store).unwrap();
    drop(store);
    drop(owner);
    let reopened = crate::RedbStorage::open(&path).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(reopened.store());
    verify_diskann_reopen(&store, generation).unwrap();
}

#[test]
fn diskann_bounded_build_seals_and_reopens_complete_redb_artifacts() {
    let directory = tempfile::tempdir().unwrap();
    let temporary = tempfile::tempdir().unwrap();
    let path = directory.path().join("built.redb");
    let (generation, memory_peak, temporary_peak) = {
        let owner = crate::RedbStorage::open(&path).unwrap();
        let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
        verify_diskann_built_generation(&store, temporary.path()).unwrap()
    };
    assert!(std::fs::read_dir(temporary.path())
        .unwrap()
        .next()
        .is_none());
    eprintln!("redb DiskANN build: memory={memory_peak}, encrypted temporary={temporary_peak}");
    drop(temporary);
    let owner = crate::RedbStorage::open(&path).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
    verify_diskann_built_reopen(&store, generation).unwrap();
}

#[test]
fn diskann_pruning_preserves_late_changes_and_reopens_in_redb() {
    use uqa_storage::key_value::conformance::{
        verify_diskann_pruning, verify_diskann_pruning_reopen,
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("pruning.redb");
    let generation = {
        let owner = crate::RedbStorage::open(&path).unwrap();
        let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
        verify_diskann_pruning(&store).unwrap()
    };
    let owner = crate::RedbStorage::open(&path).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
    verify_diskann_pruning_reopen(&store, generation).unwrap();
}

#[test]
fn diskann_maintenance_source_preserves_census_builds_and_reopens_in_redb() {
    use uqa_storage::key_value::{
        conformance::{verify_diskann_maintenance_reopen, verify_diskann_maintenance_source},
        KeyValueStorageBackend,
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("maintenance-source.redb");
    let generation = {
        let owner = crate::RedbStorage::open(&path).unwrap();
        let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
        verify_diskann_maintenance_source(&KeyValueStorageBackend::new(store)).unwrap()
    };
    let owner = crate::RedbStorage::open(&path).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
    verify_diskann_maintenance_reopen(&KeyValueStorageBackend::new(store), generation).unwrap();
}

#[test]
fn diskann_build_ownership_protects_live_and_retained_sources() {
    let directory = tempfile::tempdir().unwrap();
    let owner = crate::RedbStorage::open(directory.path().join("ownership.redb")).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
    uqa_storage::key_value::conformance::verify_diskann_build_ownership(&store).unwrap();
    uqa_storage::key_value::conformance::verify_diskann_publication_ownership(&store).unwrap();
}

#[test]
fn diskann_maintenance_uses_finite_key_only_discovery_and_vacuum() {
    use redb::{ReadableDatabase, ReadableTableMetadata};
    let directory = tempfile::tempdir().unwrap();
    let owner = crate::RedbStorage::open(directory.path().join("maintenance.redb")).unwrap();
    let store: Arc<dyn KeyValueStore> = Arc::new(owner.store());
    for _ in 0..3 {
        uqa_storage::key_value::conformance::verify_diskann_maintenance(&store).unwrap();
        let records = owner.record_store().unwrap();
        let read = records.history.database.begin_read().unwrap();
        assert_eq!(
            read.open_table(super::super::HEADS).unwrap().len().unwrap(),
            2
        );
        assert_eq!(
            read.open_table(super::super::VERSIONS)
                .unwrap()
                .len()
                .unwrap(),
            0
        );
    }
}
