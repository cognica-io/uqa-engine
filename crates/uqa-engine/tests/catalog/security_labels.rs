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
fn catalog_and_provider_resolution_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/security_label_catalog_oracle.expected.json"),
    );
}

fn register_dummy(engine: &uqa_engine::Engine) {
    engine
        .register_security_label_provider("dummy", |check| {
            let (state, message) = match check.label {
                None | Some("unclassified" | "classified") => return Ok(()),
                Some("secret" | "top secret") if check.superuser => return Ok(()),
                Some(label @ ("secret" | "top secret")) => {
                    ("42501", format!("only superuser can set '{label}' label"))
                }
                Some(label) => ("42602", format!("'{label}' is not a valid security label")),
            };
            Err(uqa_sql::SQLError::Routine {
                sqlstate: state.into(),
                message,
            })
        })
        .unwrap();
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn security_label_view_locks_each_underlying_catalog(#[case] provider: usize) {
    use std::collections::BTreeSet;
    use uqa_sql::catalog::{SystemRelation, VirtualRelation};

    let directory = tempfile::tempdir().unwrap();
    let writer = crate::open_test_provider(provider, &directory.path().join("view_locks"));
    let reader = writer.new_session().unwrap();
    reader.sql("SET lock_timeout = '100ms'", &[]).unwrap();
    let sources: BTreeSet<_> = SystemRelation::Projected(VirtualRelation::PgSecLabels)
        .view_sources()
        .iter()
        .map(|source| source.qualified_name())
        .collect();
    assert_eq!(sources.len(), 15);
    for source in sources {
        let exclusive = format!("LOCK TABLE {source} IN ACCESS EXCLUSIVE MODE");
        writer.sql(&format!("BEGIN; {exclusive}"), &[]).unwrap();
        let err = reader
            .sql("SELECT count(*) FROM pg_catalog.pg_seclabels", &[])
            .unwrap_err();
        assert_eq!(err.sqlstate(), Some("55P03"), "{source}: {err}");
        reader.sql("BEGIN", &[]).unwrap();
        let err = reader
            .sql(
                "LOCK TABLE pg_catalog.pg_seclabels IN ACCESS SHARE MODE NOWAIT",
                &[],
            )
            .unwrap_err();
        assert_eq!(err.sqlstate(), Some("55P03"), "{source}: {err}");
        reader.sql("ROLLBACK", &[]).unwrap();
        writer.sql("ROLLBACK", &[]).unwrap();

        reader
            .sql("BEGIN; SELECT count(*) FROM pg_catalog.pg_seclabels", &[])
            .unwrap();
        writer.sql("BEGIN", &[]).unwrap();
        let err = writer.sql(&format!("{exclusive} NOWAIT"), &[]).unwrap_err();
        assert_eq!(err.sqlstate(), Some("55P03"), "{source}: {err}");
        writer.sql("ROLLBACK", &[]).unwrap();
        reader.sql("COMMIT", &[]).unwrap();
    }
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn registered_provider_ownership_rename_and_removal_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    register_dummy(&engine);
    crate::pg18_oracle::verify(
        &engine,
        include_str!(
            "../../../../tests/parity/pg18/registered_security_label_oracle.expected.json"
        ),
    );
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn local_and_shared_label_rows_retain_their_postgresql_lock_modes(#[case] provider: usize) {
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let writer = crate::open_test_provider(provider, &directory.path().join("locks"));
    let reader = writer.new_session().unwrap();
    register_dummy(&writer);
    writer
        .sql(
            "CREATE TABLE label_lock_row (id integer); CREATE ROLE label_lock_role;
         SECURITY LABEL ON TABLE label_lock_row IS 'unclassified';
         SECURITY LABEL ON ROLE label_lock_role IS 'unclassified'",
            &[],
        )
        .unwrap();
    for value in ["'classified'", "NULL"] {
        writer
            .sql(
                &format!(
                    "BEGIN; SECURITY LABEL ON TABLE label_lock_row IS {value};
                      SECURITY LABEL ON ROLE label_lock_role IS {value}"
                ),
                &[],
            )
            .unwrap();
        for catalog in ["pg_seclabel", "pg_shseclabel"] {
            for mode in ["KEY SHARE", "SHARE", "NO KEY UPDATE", "UPDATE"] {
                let sql =
                    format!("SELECT label FROM {catalog} WHERE provider='dummy' FOR {mode} NOWAIT");
                let result = reader.sql(&sql, &[]);
                if value == "'classified'" && mode == "KEY SHARE" {
                    let rows = result.unwrap().rows;
                    assert_eq!(rows.len(), 1);
                    assert_eq!(rows[0]["label"], Value::Str("unclassified".into()));
                } else {
                    assert_eq!(result.unwrap_err().sqlstate(), Some("55P03"), "{sql}");
                }
            }
        }
        writer.sql("ROLLBACK", &[]).unwrap();
    }
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn dependency_deletion_waits_for_labels_on_catalog_objects(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let writer = crate::open_test_provider(provider, &directory.path().join("objects"));
    let dropper = writer.new_session().unwrap();
    register_dummy(&writer);
    dropper.sql("SET lock_timeout = '100ms'", &[]).unwrap();
    for (create, target, remove) in [
        (
            "CREATE SCHEMA label_namespace",
            "SCHEMA label_namespace",
            "DROP SCHEMA label_namespace",
        ),
        (
            "CREATE DOMAIN label_domain AS integer",
            "DOMAIN label_domain",
            "DROP DOMAIN label_domain",
        ),
        (
            "CREATE FUNCTION label_function() RETURNS integer LANGUAGE SQL AS $$SELECT 1$$",
            "FUNCTION label_function()",
            "DROP FUNCTION label_function()",
        ),
        (
            "CREATE SCHEMA label_owner; CREATE DOMAIN label_owner.member AS text",
            "DOMAIN label_owner.member",
            "DROP SCHEMA label_owner CASCADE",
        ),
    ] {
        writer.sql(create, &[]).unwrap();
        writer
            .sql(
                &format!("BEGIN; SECURITY LABEL ON {target} IS 'classified'"),
                &[],
            )
            .unwrap();
        let error = dropper.sql(remove, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("55P03"), "{remove}: {error}");
        writer.sql("COMMIT", &[]).unwrap();
        let labels = "SELECT label FROM pg_seclabel WHERE provider = 'dummy'";
        assert_eq!(dropper.sql(labels, &[]).unwrap().rows.len(), 1, "{target}");
        dropper.sql(remove, &[]).unwrap();
        assert!(writer.sql(labels, &[]).unwrap().rows.is_empty(), "{target}");
    }
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn labels_persist_across_sessions_and_reopen_while_callbacks_are_session_local(
    #[case] provider: usize,
) {
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("labels");
    let query = "SELECT objoid,objsubid,provider,label FROM pg_seclabels ORDER BY objsubid";
    let label = "SECURITY LABEL FOR dummy ON TABLE stored_label IS 'classified'";
    let original = {
        let writer = crate::open_test_provider(provider, &path);
        writer
            .sql("CREATE TABLE stored_label (id integer)", &[])
            .unwrap();
        register_dummy(&writer);
        writer.sql(label, &[]).unwrap();
        writer
            .sql(
                "SECURITY LABEL ON COLUMN stored_label.id IS 'unclassified'",
                &[],
            )
            .unwrap();
        let original = writer.sql(query, &[]).unwrap().rows;
        assert_eq!(original.len(), 2);
        let reader = writer.new_session().unwrap();
        assert_eq!(reader.sql(query, &[]).unwrap().rows, original);
        assert_eq!(
            reader.sql(label, &[]).unwrap_err().sqlstate(),
            Some("22023")
        );
        original
    };
    {
        let db = crate::open_test_provider(provider, &path);
        assert_eq!(db.sql(query, &[]).unwrap().rows, original);
        assert_eq!(db.sql(label, &[]).unwrap_err().sqlstate(), Some("22023"));
        register_dummy(&db);
        db.sql(
            "BEGIN; SECURITY LABEL ON TABLE stored_label IS NULL; ROLLBACK",
            &[],
        )
        .unwrap();
        assert_eq!(db.sql(query, &[]).unwrap().rows, original);
        db.sql("SECURITY LABEL ON TABLE stored_label IS NULL", &[])
            .unwrap();
    }
    let db = crate::open_test_provider(provider, &path);
    let remaining = db.sql(query, &[]).unwrap().rows;
    assert_eq!(remaining.as_slice(), &original[1..]);
    assert_eq!(remaining[0]["label"], Value::Str("unclassified".into()));
}
