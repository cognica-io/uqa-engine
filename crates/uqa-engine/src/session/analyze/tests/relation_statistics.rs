//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::tests::providers::Provider;

const DATABASE_METADATA: &str =
    include_str!("../../../../../../tests/parity/pg18/database_statistics_metadata.expected.json");
const DATABASE_TRANSACTIONS: &str = include_str!(
    "../../../../../../tests/parity/pg18/database_statistics_transactions.expected.json"
);
const DATABASE_DELTAS: &str =
    include_str!("../../../../../../tests/parity/pg18/database_statistics_deltas.expected.json");
const IO_LIFETIME: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_io_lifetime.expected.json"
);
const IO_METADATA: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_io_metadata.expected.json"
);
const IO_ACCESS: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_io_access.expected.json");
const IO_SEQUENCE: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_io_sequence.expected.json"
);
const IO_INTROSPECTION: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_io_introspection.expected.json"
);
const MUTATION_SCAN: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_mutation_scan.expected.json"
);
const INDEX_LIFETIME: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_index_lifetime.expected.json"
);
const INDEX: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_index.expected.json");
const VIEW_METADATA: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_view_metadata.expected.json"
);
const VIEW_ACCESS: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_view_access.expected.json"
);
const ACCESS: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_access.expected.json");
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
        ACCESS,
        INDEX,
        MUTATION_SCAN,
        INDEX_LIFETIME,
        VIEW_METADATA,
        VIEW_ACCESS,
        IO_METADATA,
        IO_ACCESS,
        IO_SEQUENCE,
        IO_INTROSPECTION,
        IO_LIFETIME,
        DATABASE_METADATA,
        DATABASE_TRANSACTIONS,
        DATABASE_DELTAS
    )]
    transcript: &str,
) {
    let dir = tempfile::tempdir().unwrap();
    let engine = provider.open(&dir.path().join("activity"));
    // Each transcript fixes the order of SQL commands and statistics publication in one backend.
    engine.drive_statistics_manually();
    crate::tests::pg18_oracle::verify(&engine, transcript);
}

#[test]
fn database_counts_the_last_temporary_file_handle_in_its_creating_session() {
    use std::io::Write;
    use uqa_core::Value;
    let engine = crate::Engine::new();
    let other = crate::Engine::new();
    let usage = |db: &crate::Engine| {
        db.sql("SELECT pg_stat_force_next_flush()", &[]).unwrap();
        let rows=db.sql("SELECT temp_files,temp_bytes FROM pg_stat_database WHERE datname=current_database()",&[]).unwrap().rows;
        (rows[0]["temp_files"].clone(), rows[0]["temp_bytes"].clone())
    };
    assert_eq!(usage(&engine), (Value::Int(0), Value::Int(0)));
    let (last, bytes) = {
        let _scope = engine.runtime.diagnostics.io_context().enter();
        let mut file = uqa_storage::temporary_file::TemporaryFile::new().unwrap();
        file.write_all(b"temporary tuple").unwrap();
        let bytes = std::fs::metadata(file.path()).unwrap().len();
        (file.reopen().unwrap(), i64::try_from(bytes).unwrap())
    };
    assert!(bytes > 0);
    assert_eq!(usage(&engine), (Value::Int(0), Value::Int(0)));
    {
        let _scope = other.runtime.diagnostics.io_context().enter();
        drop(last);
    }
    assert_eq!(usage(&other), (Value::Int(0), Value::Int(0)));
    assert_eq!(usage(&engine), (Value::Int(1), Value::Int(bytes)));
    engine.sql("SELECT pg_stat_reset()", &[]).unwrap();
    assert_eq!(usage(&engine), (Value::Int(0), Value::Int(0)));
}
