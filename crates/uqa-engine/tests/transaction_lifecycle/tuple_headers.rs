//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::pg18_oracle;

#[rstest::rstest]
#[case::lock_and_write(include_str!("../../../../tests/parity/pg18/row_lock_writer_header.expected.json"))]
#[case::version_attributes(include_str!("../../../../tests/parity/pg18/tuple_version_system_attributes.expected.json"))]
#[case::surviving_commands(include_str!("../../../../tests/parity/pg18/surviving_version_commands.expected.json"))]
#[case::outgoing_commands(include_str!("../../../../tests/parity/pg18/ordered_outgoing_command_images.expected.json"))]
fn physical_headers_match_postgresql(
    #[case] transcript: &str,
    #[values(0, 1, 2, 3)] provider: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    pg18_oracle::verify(&engine, transcript);
}
