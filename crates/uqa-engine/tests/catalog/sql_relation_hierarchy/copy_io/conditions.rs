//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! COPY filters run before streaming effects or partition routing.

use super::{copy_engine, copy_to_string, exec};

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn copy_conditions_match_postgresql_before_reading_input(#[case] provider: usize) {
    let temporary = tempfile::tempdir().unwrap();
    let database = copy_engine(provider, &temporary.path().join("filter.db"));
    let expected: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../tests/parity/pg18/copy_conditions.expected.json"
    ))
    .unwrap();
    let mut differences = Vec::new();
    for case in expected["cases"].as_array().unwrap() {
        let sql = case["sql"].as_str().unwrap();
        if case["error"].is_null() {
            exec(&database, sql);
            continue;
        }
        let result = database.copy_from(sql, std::io::empty());
        let actual = result
            .err()
            .as_ref()
            .map(crate::pg18_oracle::error_fields)
            .unwrap_or_default();
        if !crate::pg18_oracle::error_matches(&actual, &case["error"]) {
            differences.push(format!(
                "{sql}\nexpected {}\nobserved {actual}",
                case["error"]
            ));
        }
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn copy_qualifies_converted_defaults_before_routing_and_triggers(#[case] provider: usize) {
    let temporary = tempfile::tempdir().unwrap();
    let database = copy_engine(provider, &temporary.path().join("filter.db"));
    exec(
        &database,
        "CREATE TABLE samples(x integer, y integer DEFAULT 4) PARTITION BY RANGE (x)",
    );
    exec(
        &database,
        "CREATE TABLE positive PARTITION OF samples FOR VALUES FROM (1) TO (10)",
    );
    exec(&database,"CREATE FUNCTION shift_sample() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.y := NEW.y + 10; RETURN NEW; END $$");
    exec(&database,"CREATE TRIGGER shift_sample BEFORE INSERT ON positive FOR EACH ROW EXECUTE FUNCTION shift_sample()");
    let command =
        "COPY samples (x) FROM STDIN WITH (FORMAT csv, HEADER) WHERE samples.x BETWEEN 1 AND y";
    assert_eq!(
        database
            .copy_from(command, &b"x\n-2\n\n1\n4\n5\n21\n"[..])
            .unwrap(),
        2
    );
    let snapshot = "COPY (SELECT x,y FROM samples ORDER BY x) TO STDOUT";
    assert_eq!(copy_to_string(&database, snapshot), "1\t14\n4\t14\n");
    let failure = database
        .copy_from(command, &b"x\n2\nbad\n"[..])
        .unwrap_err();
    assert_eq!(failure.sqlstate(), Some("22P02"));
    assert_eq!(copy_to_string(&database, snapshot), "1\t14\n4\t14\n");
}
