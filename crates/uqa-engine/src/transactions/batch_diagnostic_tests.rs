//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::Engine;

#[test]
fn diagnostics_distinguish_vector_dimensions_and_both_text_index_boundaries() {
    let engine = Engine::new();
    engine.sql("CREATE TABLE diagnostic_items (id INTEGER PRIMARY KEY, body TEXT, embedding VECTOR(3))", &[]).unwrap();
    let vector = engine
        .sql(
            "INSERT INTO diagnostic_items VALUES (1, 'private diagnostic value', $1)",
            &[crate::SQLParam::vector(vec![1.0, 0.0])],
        )
        .unwrap_err();
    assert_eq!(vector.sqlstate(), Some("22023"));
    assert!(matches!(
        vector,
        uqa_sql::SQLError::VectorDimMismatch {
            expected: 3,
            actual: 2
        }
    ));
    let sql_index = engine
        .sql(
            "SELECT id FROM diagnostic_items WHERE text_match(body, 'private diagnostic value')",
            &[],
        )
        .unwrap_err();
    let direct_index = uqa_sql::semantics::text_indexes::require_physical_text_index(
        "diagnostic_items",
        "body",
        &[],
        Vec::new,
    )
    .unwrap_err();
    for error in [sql_index, direct_index] {
        assert_eq!(error.sqlstate(), Some("42804"));
        assert!(matches!(error, uqa_sql::SQLError::TextIndexRequired { .. }));
        assert!(error.to_string().contains("has no text index"));
    }
}

#[test]
fn diagnosed_batch_retains_second_member_and_rolls_back_all_writes() {
    let engine = Engine::new();
    engine
        .sql(
            "CREATE TABLE diagnostic_items (id INTEGER PRIMARY KEY)",
            &[],
        )
        .unwrap();
    let error = engine
        .sql_batch_diagnosed(&[
            ("INSERT INTO diagnostic_items VALUES (1)", &[]),
            ("SELECT absent_column FROM diagnostic_items", &[]),
            ("INSERT INTO diagnostic_items VALUES (3)", &[]),
        ])
        .unwrap_err();
    assert_eq!(error.statement_index, Some(1));
    assert_eq!(error.error.sqlstate(), Some("42703"));
    assert!(engine
        .sql("SELECT * FROM diagnostic_items", &[])
        .unwrap()
        .rows
        .is_empty());
    engine
        .sql("INSERT INTO diagnostic_items VALUES (4)", &[])
        .unwrap();
    assert_eq!(
        engine
            .sql("SELECT * FROM diagnostic_items", &[])
            .unwrap()
            .rows
            .len(),
        1
    );
}

#[test]
fn diagnosed_batch_retains_parser_position_and_success_semantics() {
    let engine = Engine::new();
    let error = engine
        .sql_batch_diagnosed(&[("SELECT 1", &[]), ("SELECT )", &[])])
        .unwrap_err();
    assert_eq!(error.statement_index, Some(1));
    assert_eq!(error.error.sqlstate(), Some("42601"));
    assert_eq!(error.error.position(), Some(8));
    let diagnosed = engine
        .sql_batch_diagnosed(&[("SELECT 1 AS n", &[]), ("SELECT 2 AS n", &[])])
        .unwrap();
    let original = engine
        .sql_batch(&[("SELECT 1 AS n", &[]), ("SELECT 2 AS n", &[])])
        .unwrap();
    assert_eq!(diagnosed.len(), original.len());
    for (diagnosed, original) in diagnosed.iter().zip(&original) {
        assert_eq!(diagnosed.rows, original.rows);
        assert_eq!(diagnosed.columns, original.columns);
    }
}

#[rstest::rstest]
#[case::statement(false)]
#[case::binding_batch(true)]
fn unwritten_sql_preserves_memory_tables_and_identifiers(#[case] batch: bool) {
    let engine = Engine::new();
    engine.sql("CREATE TABLE items(id text PRIMARY KEY, n bigint NOT NULL); INSERT INTO items VALUES ('a', 1)", &[]).unwrap();
    let table = engine.try_table("items").unwrap().unwrap();
    let floor = *table.next_id.read();
    let run = |sql, expected: Option<&str>| {
        let mut result = None;
        let work = allocation_counter::measure(|| {
            result = Some(if batch {
                engine.sql_batch_for_binding(&[(sql, &[])]).map(drop)
            } else {
                engine.sql(sql, &[]).map(drop)
            });
        });
        match (result.unwrap(), expected) {
            (Ok(()), None) => {}
            (Err(err), Some(code)) => assert_eq!(err.sqlstate(), Some(code), "{sql}"),
            (other, code) => panic!("{sql}: expected {code:?}, got {other:?}"),
        }
        assert_eq!(*table.next_id.read(), floor, "{sql}");
        (work.count_total, work.bytes_total)
    };
    let measure = || {
        [
            ("SELECT 1", None),
            ("SELECT 1/0", Some("22012")),
            ("INSERT INTO items VALUES ('a',2)", Some("23505")),
            ("SELECT * FROM missing", Some("42P01")),
            ("SELECT 'x'::bigint", Some("22P02")),
            ("SELEC 1", Some("42601")),
            ("UPDATE items SET n=0 WHERE id='b'", None),
        ]
        .map(|(sql, state)| run(sql, state))
    };
    measure();
    let before = measure();
    for i in 0..16 {
        engine.sql(&format!("CREATE TABLE unrelated_{i}(id TEXT PRIMARY KEY, owner_id TEXT); CREATE INDEX unrelated_{i}_o ON unrelated_{i}(owner_id)"), &[]).unwrap();
    }
    measure();
    let after = measure();
    assert_eq!(after, before);
}

#[rstest::rstest]
#[case::memory(crate::tests::providers::Provider::Memory)]
#[case::sqlite_native(crate::tests::providers::Provider::SQLiteNative)]
#[case::sqlite_kv(crate::tests::providers::Provider::SQLiteKeyValue)]
#[case::redb(crate::tests::providers::Provider::Redb)]
fn batch_undo_precedes_private_mutations(#[case] provider: crate::tests::providers::Provider) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("batches"));
    engine.sql("CREATE TABLE items(id text PRIMARY KEY, n bigint NOT NULL); INSERT INTO items VALUES ('a', 1); CREATE TEMP TABLE staged(payload text); CREATE SEQUENCE batch_sequence", &[]).unwrap();
    let temporary = engine.try_table("staged").unwrap().unwrap();
    let floor = *temporary.next_id.read();
    for write in [
        "INSERT INTO staged VALUES ('staged'), ('more')",
        "INSERT INTO items VALUES ('b', 2)",
        "UPDATE items SET n=2",
        "DELETE FROM items",
        "ALTER TABLE items ADD COLUMN changed int",
        "CREATE TABLE extra(id integer)",
        "TRUNCATE items",
        "SELECT nextval('batch_sequence')",
    ] {
        let err = engine
            .sql_batch_for_binding(&[("SELECT 1", &[]), (write, &[]), ("SELECT 1 / 0", &[])])
            .unwrap_err();
        assert_eq!(err.sqlstate(), Some("22012"), "{write}: {err}");
        assert_eq!(*temporary.next_id.read(), floor, "{write}");
        assert!(engine
            .sql("SELECT * FROM staged", &[])
            .unwrap()
            .rows
            .is_empty());
        assert!(engine.try_table("extra").unwrap().is_none());
        let rows = engine.sql("SELECT * FROM items", &[]).unwrap();
        assert_eq!(rows.columns.len(), 2, "{write}");
        assert_eq!(rows.rows.len(), 1, "{write}");
        assert_eq!(
            rows.value_at(0, 1),
            Some(&uqa_core::Value::Int(1)),
            "{write}"
        );
    }
    assert_eq!(engine.nextval("batch_sequence").unwrap(), 2);
}
