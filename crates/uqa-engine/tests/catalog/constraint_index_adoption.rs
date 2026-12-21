//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Index ownership, identity and enforcement through ALTER TABLE and reopen.

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn constraint_index_adoption_matches_postgresql(#[case] provider: usize) {
    crate::verify_with_reopen(
        provider,
        include_str!("../../../../tests/parity/pg18/constraint_index_adoption.expected.json"),
        crate::reopen_at_marker(),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn constraint_index_eligibility_matches_postgresql(#[case] provider: usize) {
    crate::verify_with_reopen(
        provider,
        include_str!("../../../../tests/parity/pg18/constraint_index_eligibility.expected.json"),
        crate::reopen_at_marker(),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn constraint_index_namespace_matches_postgresql(#[case] provider: usize) {
    crate::verify_with_reopen(
        provider,
        include_str!("../../../../tests/parity/pg18/constraint_index_namespace.expected.json"),
        crate::reopen_at_marker(),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn constraint_index_storage_matches_postgresql(#[case] provider: usize) {
    crate::verify_with_reopen(
        provider,
        include_str!("../../../../tests/parity/pg18/constraint_index_storage.expected.json"),
        crate::reopen_at_marker(),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn name_conflicts_report_the_owning_relation_and_roll_back_adoption(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("keys.db"));
    engine
        .sql(
            "CREATE TABLE src(i int CONSTRAINT positive CHECK(i>0));
                CREATE UNIQUE INDEX standalone ON src(i);",
            &[],
        )
        .unwrap();
    let result = engine
        .sql("SELECT 'src'::regclass::oid::bigint", &[])
        .unwrap();
    let Some(uqa_core::Value::Int(oid)) = result.value_at(0, 0) else {
        panic!("relation OID")
    };
    for (sql, name) in [
        ("ALTER TABLE src ADD CONSTRAINT positive UNIQUE USING INDEX standalone", "positive"),
        ("ALTER TABLE src ADD UNIQUE USING INDEX standalone, ADD UNIQUE USING INDEX standalone", "standalone"),
        ("ALTER TABLE src ADD CONSTRAINT ua UNIQUE USING INDEX standalone, ADD CONSTRAINT ub UNIQUE USING INDEX standalone", "ub"),
    ] {
        let error=engine.sql(sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(),Some("23505"),"{sql}: {error}");
        assert_eq!(error.detail().unwrap(),format!("Key (conrelid, contypid, conname)=({oid}, 0, {name}) already exists."),"{sql}");
    }
    engine
        .sql("ALTER TABLE src ADD UNIQUE USING INDEX standalone", &[])
        .unwrap();
}
