//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::open_test_provider;

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn physical_tuple_positions_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = open_test_provider(provider, &directory.path().join("positions.db"));
    crate::pg18_oracle::verify(&engine, include_str!("physical_tuple_positions.json"));
    crate::pg18_oracle::verify(&engine, include_str!("physical_tuple_position_names.json"));
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn system_attribute_index_methods_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = open_test_provider(provider, &directory.path().join("indexes.db"));
    crate::pg18_oracle::verify(&engine, include_str!("system_attribute_indexes.json"));
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn relation_attribute_slots_match_postgresql_and_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("relation-attribute-slots.db");
    let engine = open_test_provider(provider, &path);
    let reference: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/parity/pg18/relation_attribute_slots_oracle.expected.json"
    ))
    .unwrap();
    let mut initial = reference.clone();
    initial["cases"]
        .as_array_mut()
        .unwrap()
        .retain(|case| case["reopen"] != true);
    crate::pg18_oracle::verify(&engine, &initial.to_string());
    let mut durable = reference;
    durable["cases"]
        .as_array_mut()
        .unwrap()
        .retain(|case| case["reopen"] == true);
    if provider == 0 {
        crate::pg18_oracle::verify(&engine, &durable.to_string());
    } else {
        drop(engine);
        let reopened = open_test_provider(provider, &path);
        crate::pg18_oracle::verify(&reopened, &durable.to_string());
    }
}
