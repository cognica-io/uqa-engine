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
fn full_and_incremental_restores_preserve_range_casts_and_catalog_privileges(
    #[case] provider: Provider,
) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "CREATE ROLE cast_reader;
         CREATE TYPE cast_kept AS RANGE (subtype=integer, multirange_type_name=cast_kept_multi);
         CREATE TYPE cast_old AS RANGE (subtype=integer, multirange_type_name=cast_old_multi)",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "ALTER TYPE cast_kept_multi RENAME TO cast_renamed_multi;
         DROP TYPE cast_old;
         CREATE TYPE cast_new AS RANGE (subtype=integer, multirange_type_name=cast_new_multi);
         REVOKE SELECT ON pg_catalog.pg_cast FROM PUBLIC",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine.sql(
                "SELECT k.oid AS cast_oid, k.castsource, k.casttarget, k.castfunc,
                        s.typname AS source_name, t.typname AS target_name,
                        c.reltype, has_table_privilege('cast_reader', c.oid, 'SELECT') AS readable
                 FROM pg_catalog.pg_cast k
                 JOIN pg_type s ON s.oid = k.castsource
                 JOIN pg_type t ON t.oid = k.casttarget
                 CROSS JOIN pg_class c
                 WHERE c.oid = 'pg_cast'::regclass AND s.typname IN ('cast_kept','cast_new','cast_old')
                 ORDER BY s.typname",
                &[],
            ).unwrap().rows
        },
    );
    for (rows, other, target, readable) in [
        (&initial, "cast_old", "cast_kept_multi", true),
        (&changed, "cast_new", "cast_renamed_multi", false),
    ] {
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["source_name"], Value::Str("cast_kept".into()));
        assert_eq!(rows[1]["source_name"], Value::Str(other.into()));
        assert_eq!(rows[0]["target_name"], Value::Str(target.into()));
        assert_eq!(rows[0]["reltype"], Value::Int(10_043));
        assert_eq!(rows[0]["readable"], Value::Bool(readable));
    }
    for column in ["cast_oid", "castsource", "casttarget", "castfunc"] {
        assert_eq!(initial[0][column], changed[0][column], "{column}");
    }
    assert_ne!(initial[1]["cast_oid"], changed[1]["cast_oid"]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn full_and_incremental_restores_preserve_encoding_names_and_conversion_privileges(
    #[case] provider: Provider,
) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "CREATE ROLE encoding_reader;
         CREATE TABLE spellings(id integer PRIMARY KEY, spelling name);
         INSERT INTO spellings VALUES (1,'U-t_F8'),(2,'latin1'),(3,'win1252')",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine.sql("REVOKE SELECT ON pg_catalog.pg_conversion FROM PUBLIC;
         REVOKE EXECUTE ON FUNCTION pg_catalog.iso8859_1_to_utf8(integer,integer,cstring,internal,integer,boolean) FROM PUBLIC;
         UPDATE spellings SET spelling='latin1'||repeat('-',70) WHERE id=2;
         DELETE FROM spellings WHERE id=3;
         INSERT INTO spellings VALUES (4,'Windows-1251')", &[]).unwrap();
        },
        |engine| {
            engine.sql(
            "SELECT s.id,s.spelling,pg_char_to_encoding(s.spelling) AS encoding,
                    c.oid AS conversion,p.oid AS routine,p.probin,
                    has_table_privilege('encoding_reader','pg_catalog.pg_conversion','SELECT') AS readable,
                    has_function_privilege('encoding_reader',p.oid,'EXECUTE') AS callable
             FROM spellings s CROSS JOIN pg_catalog.pg_conversion c
             JOIN pg_catalog.pg_proc p ON c.conproc=p.oid
             WHERE c.conname='iso_8859_1_to_utf8' ORDER BY s.id",
            &[],
        ).unwrap().rows
        },
    );
    for (rows, ids, encodings, granted) in [
        (&initial, [1, 2, 3], [6, 8, 24], true),
        (&changed, [1, 2, 4], [6, 8, 23], false),
    ] {
        assert_eq!(rows.len(), ids.len());
        for ((row, id), encoding) in rows.iter().zip(ids).zip(encodings) {
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(row["encoding"], Value::Int(encoding));
            assert_eq!(row["conversion"], Value::Int(4518));
            assert_eq!(row["routine"], Value::Int(4374));
            assert_eq!(
                row["probin"],
                Value::Str("$libdir/utf8_and_iso8859_1".into())
            );
            assert_eq!(row["readable"], Value::Bool(granted));
            assert_eq!(row["callable"], Value::Bool(granted));
        }
    }
    assert_eq!(initial[0]["spelling"], changed[0]["spelling"]);
    assert_eq!(
        changed[1]["spelling"],
        Value::Str(format!("latin1{}", "-".repeat(57)))
    );
}
