//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_column_types_retain_check_and_index_inputs(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                r#"CREATE TABLE accounts(name text COLLATE "C", id integer);
                   INSERT INTO accounts VALUES(chr(192), 1);
                   CREATE UNIQUE INDEX folded ON accounts(lower(name));
                   CREATE VIEW keep AS SELECT id FROM accounts;
                   CREATE VIEW drop_me AS SELECT name FROM accounts;
                   CREATE TABLE members(name text COLLATE "C", CONSTRAINT lowercase CHECK (lower(name) = name));
                   CREATE TABLE activity(name text COLLATE "C");
                   INSERT INTO activity VALUES (chr(192) || 'B');
                   CREATE UNIQUE INDEX matches ON activity(name) WHERE name ILIKE chr(224) || 'b';"#,
                &[],
            ).unwrap();
        },
        |db| {
            db.sql(
                "DROP VIEW drop_me;
                 ALTER TABLE accounts ALTER COLUMN name TYPE text COLLATE pg_unicode_fast;
                 ALTER TABLE members ALTER COLUMN name TYPE text COLLATE pg_unicode_fast;
                 ALTER TABLE activity ALTER COLUMN name TYPE text COLLATE pg_unicode_fast;
                 CREATE VIEW added AS SELECT name FROM members;",
                &[],
            )
            .unwrap();
        },
        |db| {
            let attempt = |sql| {
                db.sql("BEGIN", &[]).unwrap();
                let result = db.sql(sql, &[]);
                db.sql("ROLLBACK", &[]).unwrap();
                result
                    .err()
                    .map(|error| error.sqlstate().expect("SQLSTATE").to_owned())
            };
            [
                attempt("ALTER TABLE accounts ALTER COLUMN id TYPE bigint"),
                attempt("ALTER TABLE accounts ALTER COLUMN name TYPE varchar"),
                attempt("ALTER TABLE members ALTER COLUMN name TYPE varchar"),
                attempt("INSERT INTO accounts VALUES (chr(224), 2)"),
                attempt("INSERT INTO members VALUES (chr(192))"),
                attempt("INSERT INTO activity VALUES (chr(192) || 'B')"),
            ]
        },
    );
    assert_eq!(
        initial,
        [
            Some("0A000".into()),
            Some("0A000".into()),
            None,
            None,
            None,
            None
        ]
    );
    assert_eq!(
        changed,
        [
            Some("0A000".into()),
            None,
            Some("0A000".into()),
            Some("23505".into()),
            Some("23514".into()),
            Some("23505".into())
        ]
    );
}
