//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn scalar_overloads_preserve_stored_bindings_and_values(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                r#"CREATE TABLE measurements (id int PRIMARY KEY, payload bytea, amount numeric, mask varbit,
                    CHECK (scale(trim_scale(amount)) = min_scale(amount) AND substring(mask FROM 1) <> B''));
                 ALTER TABLE measurements ADD COLUMN keys jsonb DEFAULT '{"a":1}';
                 ALTER TABLE measurements ADD CHECK (keys ? 'a' AND jsonb_exists_all(keys, ARRAY['a', NULL]));
                 CREATE INDEX measurement_digest ON measurements (sha256(payload));
                 CREATE FUNCTION fingerprint(bytea) RETURNS bytea IMMUTABLE LANGUAGE SQL RETURN sha224($1);
                 CREATE VIEW summaries AS SELECT id, fingerprint(payload) AS digest, sha384(payload) AS proof,
                    scale(amount) AS places, min_scale(amount) AS minimum, trim_scale(amount)::text AS trimmed,
                    substring(mask FROM 2 FOR 9) AS part, jsonb_exists(keys,'a') AS present,
                    keys ?| ARRAY['b',NULL] AS added, gcd(amount, 0.15)::text AS divisor,
                    lcm(amount, 0.15)::text AS multiple, div(amount, 0.15) AS quotient FROM measurements;
                 INSERT INTO measurements(id, payload, amount, mask) VALUES (1, 'first', 1.2300, B'101010101010'), (2, 'retired', 1, B'10'),
                    (3, 'kept', 20.000, B'011')"#,
                &[],
            ).unwrap();
        },
        |db| {
            db.sql(
                r#"UPDATE measurements SET payload = 'changed', amount = 2.000, mask = B'0011', keys = '["a","b"]' WHERE id = 1;
                 DELETE FROM measurements WHERE id = 2;
                 INSERT INTO measurements(id, payload, amount, mask) VALUES (4, 'added', 0.00500, B'110');
                 CREATE OR REPLACE FUNCTION fingerprint(bytea) RETURNS bytea IMMUTABLE LANGUAGE SQL RETURN sha512($1)"#,
                &[],
            ).unwrap();
        },
        |db| {
            let rows = db
                .sql(
                    "SELECT *, octet_length(digest) AS bytes FROM summaries ORDER BY id",
                    &[],
                )
                .unwrap()
                .rows;
            let found = db
                .sql(
                    "SELECT id FROM measurements WHERE sha256(payload) = sha256('kept')",
                    &[],
                )
                .unwrap()
                .rows;
            assert_eq!(found.len(), 1);
            assert_eq!(found[0]["id"], Value::Int(3));
            db.sql("BEGIN", &[]).unwrap();
            let error = db
                .sql("INSERT INTO measurements VALUES (5, 'bad', 1, B'')", &[])
                .unwrap_err();
            assert_eq!(error.sqlstate(), Some("23514"), "{error}");
            db.sql("ROLLBACK", &[]).unwrap();
            rows
        },
    );
    assert_eq!(before.len(), 3);
    assert_eq!(after.len(), 3);
    assert_eq!(before[0]["bytes"], Value::Int(28));
    assert_eq!(after[0]["bytes"], Value::Int(64));
    assert_eq!(before[0]["trimmed"], Value::Str("1.23".into()));
    assert_eq!(after[0]["trimmed"], Value::Str("2".into()));
    assert_ne!(before[0]["part"], after[0]["part"]);
    assert_eq!(before[0]["divisor"], Value::Str("0.0300".into()));
    assert_eq!(after[0]["multiple"], Value::Str("6.000".into()));
    assert_eq!(before[0]["added"], Value::Bool(false));
    assert_eq!(after[0]["added"], Value::Bool(true));
    assert_eq!(before[2]["proof"], after[1]["proof"]);
    assert_eq!(after[2]["id"], Value::Int(4));
}
