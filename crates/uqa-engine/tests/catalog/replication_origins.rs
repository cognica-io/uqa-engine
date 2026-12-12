//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

const DEFINITIONS: &str =
    include_str!("../../../../tests/parity/pg18/replication_origins.expected.json");
const NAMES: &str =
    include_str!("../../../../tests/parity/pg18/replication_origin_names.expected.json");
const KEYS: &str =
    include_str!("../../../../tests/parity/pg18/replication_origin_keys.expected.json");
const TRANSACTIONS: &str =
    include_str!("../../../../tests/parity/pg18/replication_origin_transactions.expected.json");
const BINDING: &str =
    include_str!("../../../../tests/parity/pg18/replication_origin_binding.expected.json");

const PROGRESS: &str =
    include_str!("../../../../tests/parity/pg18/replication_origin_progress.expected.json");
const WRITES: &str =
    include_str!("../../../../tests/parity/pg18/replication_origin_writes.expected.json");
const STATUS: &str =
    include_str!("../../../../tests/parity/pg18/replication_origin_status.expected.json");
const CAPACITY: &str =
    include_str!("../../../../tests/parity/pg18/replication_origin_capacity.expected.json");

const BATCHES: &str =
    include_str!("../../../../tests/parity/pg18/replication_origin_batches.expected.json");

const ABORTS: &str =
    include_str!("../../../../tests/parity/pg18/replication_origin_aborts.expected.json");

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn replication_origins_match_postgresql(
    #[case] provider: usize,
    #[values(
        DEFINITIONS,
        NAMES,
        KEYS,
        TRANSACTIONS,
        BINDING,
        PROGRESS,
        WRITES,
        STATUS,
        CAPACITY,
        BATCHES,
        ABORTS
    )]
    transcript: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("origins"));
    crate::pg18_oracle::verify(&db, transcript);
}
