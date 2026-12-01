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
        "CREATE ROLE cast_reader;
         CREATE TYPE cast_kept AS RANGE (subtype=integer, multirange_type_name=cast_kept_multi);
         CREATE TYPE cast_old AS RANGE (subtype=integer, multirange_type_name=cast_old_multi)",
        "ALTER TYPE cast_kept_multi RENAME TO cast_renamed_multi;
         DROP TYPE cast_old;
         CREATE TYPE cast_new AS RANGE (subtype=integer, multirange_type_name=cast_new_multi);
         REVOKE SELECT ON pg_catalog.pg_cast FROM PUBLIC",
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
