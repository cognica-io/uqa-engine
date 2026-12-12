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
