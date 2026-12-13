//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::tests::providers::Provider;

const DML: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_dml.expected.json");
const TRUNCATE: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_truncate.expected.json");
const TRACK: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_track.expected.json");
const CONSTRAINTS: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_constraints.expected.json"
);

const MAINTENANCE: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_maintenance.expected.json"
);
const MAINTENANCE_TRANSACTION: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_maintenance_tx.expected.json"
);
const PROCEDURE: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_procedure.expected.json");
const HOT: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_hot.expected.json");
const LIFETIME: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_lifetime.expected.json");

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn relation_statistics_match_postgresql(
    #[case] provider: Provider,
    #[values(
        DML,
        TRUNCATE,
        TRACK,
        CONSTRAINTS,
        LIFETIME,
        HOT,
        MAINTENANCE,
        MAINTENANCE_TRANSACTION,
        PROCEDURE
    )]
    transcript: &str,
) {
    let dir = tempfile::tempdir().unwrap();
    let engine = provider.open(&dir.path().join("activity"));
    // Each transcript fixes the order of SQL commands and statistics publication in one backend.
    engine.drive_statistics_manually();
    crate::tests::pg18_oracle::verify(&engine, transcript);
}
