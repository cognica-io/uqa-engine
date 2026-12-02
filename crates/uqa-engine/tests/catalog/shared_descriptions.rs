//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn shared_descriptions_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/shared_description_oracle.expected.json"),
    );
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn shared_description_row_locks_and_committed_overrides_survive_reopen(#[case] provider: usize) {
    use uqa_core::Value;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("shared");
    let read = "SELECT description FROM pg_shdescription WHERE classoid='pg_authid'::regclass";
    {
        let writer = crate::open_test_provider(provider, &path);
        writer
            .sql(
                "CREATE ROLE annotated; COMMENT ON ROLE annotated IS 'original'",
                &[],
            )
            .unwrap();
        let observer = writer.new_session().unwrap();
        for change in ["'revised'", "NULL"] {
            writer
                .sql(
                    &format!("BEGIN; COMMENT ON ROLE annotated IS {change}"),
                    &[],
                )
                .unwrap();
            for mode in ["KEY SHARE", "SHARE", "NO KEY UPDATE", "UPDATE"] {
                let sql = format!("{read} FOR {mode} NOWAIT");
                let result = observer.sql(&sql, &[]);
                if change == "'revised'" && mode == "KEY SHARE" {
                    let rows = result.unwrap().rows;
                    assert_eq!(rows.len(), 1);
                    assert_eq!(rows[0]["description"], Value::Str("original".into()));
                } else {
                    assert_eq!(result.unwrap_err().sqlstate(), Some("55P03"), "{sql}");
                }
            }
            writer.sql("ROLLBACK", &[]).unwrap();
        }
        writer.sql("BEGIN; COMMENT ON DATABASE template0 IS ''; ALTER ROLE annotated RENAME TO renamed_annotation; COMMIT", &[]).unwrap();
    }
    let reopened = crate::open_test_provider(provider, &path);
    let rows = reopened.sql("SELECT shobj_description(r.oid,'pg_authid') AS role_text, shobj_description(4,'pg_database') AS removed FROM pg_roles r WHERE rolname='renamed_annotation'", &[]).unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["role_text"], Value::Str("original".into()));
    assert_eq!(rows[0]["removed"], Value::Null);
}
