//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

const DEFINITIONS: &str =
    include_str!("../../../../tests/parity/pg18/statistics_definitions.expected.json");
const OWNERSHIP: &str =
    include_str!("../../../../tests/parity/pg18/statistics_ownership.expected.json");
const IDENTITY: &str =
    include_str!("../../../../tests/parity/pg18/statistics_identity.expected.json");

const DEPENDENCIES: &str =
    include_str!("../../../../tests/parity/pg18/statistics_dependencies.expected.json");

const RELATIONS: &str =
    include_str!("../../../../tests/parity/pg18/statistics_relations.expected.json");

const ANALYZE: &str =
    include_str!("../../../../tests/parity/pg18/statistics_analyze.expected.json");
const LIFECYCLE: &str =
    include_str!("../../../../tests/parity/pg18/statistics_lifecycle.expected.json");

const VISIBILITY: &str =
    include_str!("../../../../tests/parity/pg18/statistics_visibility.expected.json");

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn statistics_match_postgresql(
    #[case] provider: usize,
    #[values(
        DEFINITIONS,
        OWNERSHIP,
        IDENTITY,
        DEPENDENCIES,
        RELATIONS,
        ANALYZE,
        LIFECYCLE,
        VISIBILITY
    )]
    transcript: &str,
) {
    let dir = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &dir.path().join("stats"));
    crate::pg18_oracle::verify(&engine, transcript);
}
