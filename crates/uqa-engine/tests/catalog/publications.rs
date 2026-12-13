//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

const PUBLICATIONS: &str = include_str!("../../../../tests/parity/pg18/publications.expected.json");
const OPTIONS: &str =
    include_str!("../../../../tests/parity/pg18/publication_options.expected.json");
const MEMBERS: &str =
    include_str!("../../../../tests/parity/pg18/publication_members.expected.json");
const OWNERS: &str = include_str!("../../../../tests/parity/pg18/publication_owners.expected.json");
const PARTITIONS: &str =
    include_str!("../../../../tests/parity/pg18/publication_partitions.expected.json");
const INHERITANCE: &str =
    include_str!("../../../../tests/parity/pg18/publication_inheritance.expected.json");
const RELATIONS: &str =
    include_str!("../../../../tests/parity/pg18/publication_relations.expected.json");
const CHANGES: &str =
    include_str!("../../../../tests/parity/pg18/publication_changes.expected.json");

const FUNCTIONS: &str =
    include_str!("../../../../tests/parity/pg18/publication_functions.expected.json");
const DIAGNOSTICS: &str =
    include_str!("../../../../tests/parity/pg18/publication_diagnostics.expected.json");
const TRANSFERS: &str =
    include_str!("../../../../tests/parity/pg18/publication_transfers.expected.json");
const ROUTING: &str =
    include_str!("../../../../tests/parity/pg18/publication_routing.expected.json");
const FILTERS: &str =
    include_str!("../../../../tests/parity/pg18/publication_filters.expected.json");
const OVERLAP: &str =
    include_str!("../../../../tests/parity/pg18/publication_overlap.expected.json");

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn publication_catalogs_match_postgresql(
    #[case] provider: usize,
    #[values(
        PUBLICATIONS,
        OPTIONS,
        MEMBERS,
        OWNERS,
        PARTITIONS,
        CHANGES,
        FUNCTIONS,
        DIAGNOSTICS,
        TRANSFERS,
        ROUTING,
        FILTERS,
        OVERLAP,
        INHERITANCE,
        RELATIONS
    )]
    transcript: &str,
) {
    let dir = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &dir.path().join("publications"));
    crate::pg18_oracle::verify(&engine, transcript);
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn publication_writes_follow_the_selected_identity(#[case] provider: usize) {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &dir.path().join("publication_keys"));
    db.sql(
        "CREATE TABLE orders(id int UNIQUE,x int);
        INSERT INTO orders VALUES(1,1);
        CREATE PUBLICATION order_changes FOR TABLE orders",
        &[],
    )
    .unwrap();
    for sql in [
        "INSERT INTO orders VALUES (2,1) ON CONFLICT(id) DO UPDATE SET x=3",
        "MERGE INTO orders USING (VALUES(3)) v(k) ON orders.id=k
         WHEN MATCHED THEN UPDATE SET x=3
         WHEN NOT MATCHED THEN INSERT VALUES (k,1)",
        "MERGE INTO orders USING (VALUES(2)) v(k) ON orders.id=k WHEN MATCHED THEN DELETE",
    ] {
        assert_eq!(
            db.sql(sql, &[]).unwrap_err().sqlstate(),
            Some("55000"),
            "{sql}"
        );
    }
    db.sql(
        "CREATE TABLE composite_keys(a int,b int,c int,primary key(a,b));
        ALTER PUBLICATION order_changes SET TABLE composite_keys(a) WHERE(a>1)",
        &[],
    )
    .unwrap();
    assert_eq!(
        db.sql("DELETE FROM composite_keys", &[])
            .unwrap_err()
            .sqlstate(),
        Some("42P10")
    );
    db.sql(
        "ALTER PUBLICATION order_changes SET TABLE composite_keys(b,a) WHERE(a>1);
        UPDATE composite_keys SET c=2;
        CREATE TABLE generated_key(a int,b int GENERATED ALWAYS AS (a+1) STORED PRIMARY KEY,c int);
        ALTER PUBLICATION order_changes SET TABLE generated_key",
        &[],
    )
    .unwrap();
    assert_eq!(
        db.sql("UPDATE generated_key SET c=1", &[])
            .unwrap_err()
            .sqlstate(),
        Some("42P10")
    );
    db.sql(
        "ALTER PUBLICATION order_changes SET (publish_generated_columns='stored');
        UPDATE generated_key SET c=2",
        &[],
    )
    .unwrap();
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn publication_identity_checks_follow_partition_pruning(#[case] provider: usize) {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &dir.path().join("publication_pruning"));
    db.sql(
        "CREATE TABLE pub_list(k int,v int) PARTITION BY LIST(k);
         CREATE TABLE pub_blocked PARTITION OF pub_list FOR VALUES IN (11,12);
         CREATE TABLE pub_clear PARTITION OF pub_list FOR VALUES IN (1,2);
         CREATE TABLE pub_default PARTITION OF pub_list DEFAULT;
         CREATE PUBLICATION pub_barrier FOR TABLE pub_blocked;
         INSERT INTO pub_list VALUES(1,0),(2,0),(11,0),(3,0),(NULL,0)",
        &[],
    )
    .unwrap();
    for predicate in [
        "false",
        "k=1",
        "k=3",
        "k<10",
        "k IN (1,2)",
        "k BETWEEN 1 AND 3",
        "k IS NULL",
        "1=k",
        "p.k=2",
        "k=1+1",
        "k=11 AND false",
    ] {
        db.sql(
            &format!("UPDATE pub_list p SET v=v+1 WHERE {predicate}"),
            &[],
        )
        .unwrap_or_else(|error| panic!("{predicate}: {error}"));
    }
    for predicate in [
        "k=ANY(ARRAY[1,2])",
        "k=ANY(ARRAY[1,NULL])",
        "k<>ALL(ARRAY[11,12])",
        "k NOT IN(11,12)",
        "k=ALL(ARRAY[11,2])",
        "k<ANY(ARRAY[1,2])",
        "k<ALL(ARRAY[1,12])",
        "k=ANY(ARRAY[]::int[])",
        "k=ANY(NULL::int[])",
        "k NOT IN(11,12, NULL)",
    ] {
        let sql = format!("UPDATE pub_list SET v=v WHERE {predicate}");
        db.sql(&sql, &[])
            .unwrap_or_else(|error| panic!("{predicate}: {error}"));
    }
    for predicate in [
        "k<=11",
        "k IN (1,11)",
        "k IS NOT NULL",
        "k<>11",
        "k=ANY(ARRAY[1,11])",
        "k<>ALL(ARRAY[11])",
        "k<>ALL(ARRAY[]::int[])",
    ] {
        let sql = format!("UPDATE pub_list SET v=5 WHERE {predicate}");
        assert_eq!(
            db.sql(&sql, &[]).unwrap_err().sqlstate(),
            Some("55000"),
            "{sql}"
        );
    }
    // Directly naming a leaf opens it even when no row can qualify.
    assert_eq!(
        db.sql("DELETE FROM pub_blocked WHERE false", &[])
            .unwrap_err()
            .sqlstate(),
        Some("55000")
    );
    db.sql(
        "ALTER PUBLICATION pub_barrier SET TABLE pub_default;
            DELETE FROM pub_list WHERE k=11;
            DELETE FROM pub_list WHERE k=1;
            DELETE FROM pub_list WHERE k=12",
        &[],
    )
    .unwrap();
    for sql in [
        "DELETE FROM pub_list WHERE k=3",
        "DELETE FROM pub_list WHERE k IS NULL",
    ] {
        assert_eq!(
            db.sql(sql, &[]).unwrap_err().sqlstate(),
            Some("55000"),
            "{sql}"
        );
    }
    let rows = db
        .sql("SELECT k,v FROM pub_list ORDER BY k NULLS LAST", &[])
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["k"], uqa_core::Value::Int(2));
    assert_eq!(rows[0]["v"], uqa_core::Value::Int(5));
    assert_eq!(rows[1]["k"], uqa_core::Value::Int(3));
    assert_eq!(rows[1]["v"], uqa_core::Value::Int(3));
    assert_eq!(rows[2]["k"], uqa_core::Value::Null);
    assert_eq!(rows[2]["v"], uqa_core::Value::Int(1));
}
