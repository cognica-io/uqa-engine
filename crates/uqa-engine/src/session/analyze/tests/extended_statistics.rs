//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::tests::providers::Provider;

const DEFINITIONS: &str =
    include_str!("../../../../../../tests/parity/pg18/statistics_definitions.expected.json");
const OWNERSHIP: &str =
    include_str!("../../../../../../tests/parity/pg18/statistics_ownership.expected.json");
const IDENTITY: &str =
    include_str!("../../../../../../tests/parity/pg18/statistics_identity.expected.json");

const DEPENDENCIES: &str =
    include_str!("../../../../../../tests/parity/pg18/statistics_dependencies.expected.json");

const RELATIONS: &str =
    include_str!("../../../../../../tests/parity/pg18/statistics_relations.expected.json");

const ANALYZE: &str =
    include_str!("../../../../../../tests/parity/pg18/statistics_analyze.expected.json");
const LIFECYCLE: &str =
    include_str!("../../../../../../tests/parity/pg18/statistics_lifecycle.expected.json");

const VISIBILITY: &str =
    include_str!("../../../../../../tests/parity/pg18/statistics_visibility.expected.json");

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn statistics_match_postgresql(
    #[case] provider: Provider,
    #[values(
        DEFINITIONS,
        OWNERSHIP,
        IDENTITY,
        DEPENDENCIES,
        RELATIONS,
        ANALYZE,
        LIFECYCLE,
        VISIBILITY
    )]
    transcript: &str,
) {
    super::verify_statistics(provider, transcript);
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn partial_analysis_retains_a_completed_automatic_sample(#[case] provider: Provider) {
    let dir = tempfile::tempdir().unwrap();
    let engine = provider.open(&dir.path().join("statistics"));
    engine.drive_statistics_manually();
    engine
        .sql(
            "CREATE TABLE pairs(a integer, b integer, c integer);
         CREATE STATISTICS ab ON a, b FROM pairs;
         CREATE STATISTICS expression_sum ON (a + b) FROM pairs;
         INSERT INTO pairs VALUES (1,2,3),(1,1,2),(2,1,3),(NULL,2,3),(NULL,NULL,2)",
            &[],
        )
        .unwrap();
    let pair_statistics = || {
        engine.sql(
            "SELECT stxdndistinct::text AS distinct_pairs, stxddependencies::text AS dependencies,
                    stxdmcv IS NOT NULL AS has_mcv
             FROM pg_statistic_ext JOIN pg_statistic_ext_data ON stxoid=oid
             WHERE stxname = 'ab'",
            &[],
        ).unwrap().rows
    };
    assert!(pair_statistics().is_empty());
    assert!(engine.run_automatic_analyze("public.pairs").unwrap());
    let published = pair_statistics();
    assert_eq!(published.len(), 1);
    assert_eq!(
        published[0]["distinct_pairs"],
        uqa_core::Value::Str(r#"{"1, 2": 5}"#.into())
    );
    assert_eq!(published[0]["has_mcv"], uqa_core::Value::Bool(true));
    engine.sql("ANALYZE pairs(a)", &[]).unwrap();
    assert_eq!(pair_statistics(), published);
}

#[test]
fn extended_statistics_follow_the_largest_effective_column_target() {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::tests::providers::Provider::Memory.open(directory.path());
    db.drive_statistics_manually();
    db.sql(
        "SET default_statistics_target=4;
         CREATE TABLE mts(a integer,b integer);
         INSERT INTO mts SELECT i%20,i%20 FROM generate_series(1,200)g(i);
         CREATE STATISTICS mts_ab(mcv) ON a,b FROM mts",
        &[],
    )
    .unwrap();
    for (ddl, length) in [
        ("", 4),
        ("ALTER TABLE mts ALTER a SET STATISTICS 2", 4),
        ("ALTER TABLE mts ALTER b SET STATISTICS 3", 3),
        ("ALTER STATISTICS mts_ab SET STATISTICS 6", 6),
        (
            "ALTER STATISTICS mts_ab SET STATISTICS -1; ALTER TABLE mts ALTER a SET STATISTICS 0",
            6,
        ),
    ] {
        if !ddl.is_empty() {
            db.sql(ddl, &[]).unwrap();
        }
        db.sql("ANALYZE mts", &[]).unwrap();
        let result = db.sql(
            "SELECT cardinality(most_common_freqs)::bigint AS items FROM pg_stats_ext WHERE statistics_name='mts_ab'", &[]
        ).unwrap();
        assert_eq!(result.rows.len(), 1, "{ddl}");
        assert_eq!(
            result.rows[0]["items"],
            uqa_core::Value::Int(length),
            "{ddl}"
        );
    }
}
