//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

const POSITIONS: &str =
    include_str!("../../../../tests/parity/pg18/log_sequence_numbers.expected.json");
const ARITHMETIC: &str =
    include_str!("../../../../tests/parity/pg18/log_position_arithmetic.expected.json");
const SUPPORT: &str =
    include_str!("../../../../tests/parity/pg18/log_position_support.expected.json");
const RESOLUTION: &str =
    include_str!("../../../../tests/parity/pg18/log_position_resolution.expected.json");
const NAMED: &str =
    include_str!("../../../../tests/parity/pg18/log_position_named_types.expected.json");
const STORED: &str =
    include_str!("../../../../tests/parity/pg18/log_position_stored.expected.json");
const PARTITION: &str =
    include_str!("../../../../tests/parity/pg18/log_position_partition.expected.json");
const COLUMNS: &str =
    include_str!("../../../../tests/parity/pg18/log_position_columns.expected.json");

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn log_positions_match_postgresql(
    #[case] provider: usize,
    #[values(
        POSITIONS, ARITHMETIC, SUPPORT, COLUMNS, RESOLUTION, NAMED, STORED, PARTITION
    )]
    transcript: &str,
) {
    let dir = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &dir.path().join("positions"));
    crate::pg18_oracle::verify(&engine, transcript);
}
