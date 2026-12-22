//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_partition_keys_select_the_same_collation_and_route_new_rows(
    #[case] provider: Provider,
) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE COLLATION folded (provider=icu, locale='und-u-ks-level2', deterministic=false);
                    CREATE TABLE fruit(k text) PARTITION BY LIST(k COLLATE folded);
                    CREATE TABLE apples PARTITION OF fruit FOR VALUES IN ('apple');
                    CREATE TABLE obsolete PARTITION OF fruit FOR VALUES IN ('pear');
                    CREATE TABLE buckets(k text) PARTITION BY HASH(k COLLATE folded);
                    CREATE TABLE even_keys PARTITION OF buckets FOR VALUES WITH (modulus 2,remainder 0);
                    CREATE TABLE odd_keys PARTITION OF buckets FOR VALUES WITH (modulus 2,remainder 1);
                    CREATE TABLE nested_keys(k text) PARTITION BY HASH ((k COLLATE \"C\") COLLATE folded);
                    CREATE TABLE nested_even PARTITION OF nested_keys FOR VALUES WITH (modulus 2,remainder 0);
                    CREATE TABLE nested_odd PARTITION OF nested_keys FOR VALUES WITH (modulus 2,remainder 1);
                    INSERT INTO fruit VALUES ('apple'),('Pear'),('Apple');
                    INSERT INTO buckets SELECT k FROM fruit; INSERT INTO nested_keys SELECT k FROM buckets", &[]).unwrap();
        },
        |db| {
            db.sql(
                "ALTER COLLATION folded RENAME TO insensitive;
                    DROP TABLE obsolete;
                    CREATE TABLE citrus PARTITION OF fruit FOR VALUES IN ('lemon');
                    INSERT INTO fruit VALUES ('LEMON');
                    UPDATE fruit SET k='APPLE' WHERE k='Apple';
                    DELETE FROM buckets WHERE k='Pear';
                    INSERT INTO buckets VALUES ('Orange'),('ORANGE');
                    DELETE FROM nested_keys WHERE k='Pear';
                    INSERT INTO nested_keys VALUES ('Orange'),('ORANGE')",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "BEGIN; INSERT INTO fruit VALUES ('aPpLe'); INSERT INTO buckets VALUES ('aPpLe'); INSERT INTO nested_keys VALUES ('aPpLe')",
                &[],
            )
            .unwrap();
            let rows=db.sql(r#"SELECT k,tableoid::regclass::text AS leaf,pg_get_partkeydef('fruit'::regclass) AS definition
                                 FROM fruit ORDER BY k COLLATE "C""#,&[]).unwrap().rows;
            let hashes=db.sql(r#"SELECT k, tableoid::regclass::text AS leaf FROM buckets ORDER BY k COLLATE "C""#,&[]).unwrap().rows;
            let nested=db.sql(r#"SELECT k, tableoid::regclass::text AS leaf, pg_get_partkeydef('nested_keys'::regclass) AS definition FROM nested_keys ORDER BY k COLLATE "C""#,&[]).unwrap().rows;
            db.sql("ROLLBACK", &[]).unwrap();
            (rows, hashes, nested)
        },
    );
    for ((rows, hashes, nested), collation, other) in [
        (before, "folded", "obsolete"),
        (after, "insensitive", "citrus"),
    ] {
        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows.iter()
                .filter(|row| row["leaf"] == Value::Str(other.into()))
                .count(),
            1
        );
        for row in &rows {
            assert_eq!(
                row["definition"],
                Value::Str(format!("LIST (k COLLATE {collation})"))
            );
            if row["leaf"] != Value::Str(other.into()) {
                assert_eq!(row["leaf"], Value::Str("apples".into()));
            }
        }
        assert_eq!(nested.len(), hashes.len());
        for (direct, expression) in hashes.iter().zip(&nested) {
            assert_eq!(expression["k"], direct["k"]);
            assert_eq!(
                expression["definition"],
                Value::Str(format!("HASH (k COLLATE {collation})"))
            );
            assert_eq!(
                expression["leaf"] == Value::Str("nested_even".into()),
                direct["leaf"] == Value::Str("even_keys".into())
            );
        }
        let variants = hashes
            .iter()
            .filter(
                |row| matches!(&row["k"],Value::Str(text) if text.eq_ignore_ascii_case("apple")),
            )
            .collect::<Vec<_>>();
        assert_eq!(variants.len(), 3);
        assert!(variants
            .iter()
            .all(|row| row["leaf"] == variants[0]["leaf"]));
    }
}
