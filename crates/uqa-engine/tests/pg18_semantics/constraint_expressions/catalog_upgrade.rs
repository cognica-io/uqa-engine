//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Existing definitions acquire physical rows atomically during initial restoration.

use std::sync::Arc;
use uqa_core::Value;
use uqa_engine::Engine;
use uqa_storage::PersistentStorageProvider;

#[rstest::rstest]
#[case::sqlite(0)]
#[case::sqlite_key_value(1)]
#[case::redb(2)]
fn physical_constraint_initialization_preserves_all_definition_owners(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("catalog-upgrade.db");
    let provider: Arc<dyn PersistentStorageProvider> = match provider {
        0 => Arc::new(uqa_storage_sqlite::SQLiteStorageProvider::new(
            uqa_storage_sqlite::ManagedConnection::open(&path).unwrap(),
        )),
        1 => Arc::new(uqa_storage_sqlite::SQLiteKeyValueStorage::open(&path).unwrap()),
        2 => Arc::new(uqa_storage_redb::RedbStorage::open(&path).unwrap()),
        _ => unreachable!(),
    };
    let engine = Engine::from_persistent_provider(provider.clone()).unwrap();
    for sql in [
        "CREATE TABLE upgrade_relation(n integer CONSTRAINT upgrade_not_null NOT NULL,CONSTRAINT upgrade_primary PRIMARY KEY(n),CONSTRAINT upgrade_check CHECK(n>0))",
        "INSERT INTO upgrade_relation VALUES(3)",
        "CREATE TABLE referencing(n bigint CONSTRAINT upgrade_reference REFERENCES upgrade_relation(n))",
        "CREATE TABLE padded_parent(k character(8) PRIMARY KEY)",
        "CREATE TABLE named_child(v character(8) CONSTRAINT stored_reference REFERENCES padded_parent(k))",
        "INSERT INTO padded_parent VALUES ('x')",
        "CREATE DOMAIN upgrade_domain AS integer CONSTRAINT upgrade_domain_check CHECK(VALUE>0)",
        "CREATE FOREIGN DATA WRAPPER memory",
        "CREATE SERVER upgrade_server FOREIGN DATA WRAPPER memory",
        "CREATE FOREIGN TABLE upgrade_foreign(n integer,CONSTRAINT upgrade_foreign_check CHECK(n>0)) SERVER upgrade_server",
        "CREATE FUNCTION upgrade_trigger_function() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$",
        "CREATE CONSTRAINT TRIGGER upgrade_trigger AFTER INSERT ON upgrade_relation FOR EACH ROW EXECUTE FUNCTION upgrade_trigger_function()",
    ] { engine.sql(sql, &[]).unwrap(); }
    let query = "SELECT conname,contype,conkey::text,conbin IS NOT NULL AS has_node, conpfeqop::text AS parent_child, conppeqop::text AS parent_parent, conffeqop::text AS child_child FROM pg_constraint WHERE conname LIKE 'upgrade_%' ORDER BY conname";
    let expected = engine.sql(query, &[]).unwrap().rows;
    assert_eq!(expected.len(), 7);
    let key = expected
        .iter()
        .find(|row| row["contype"] == Value::Str("f".into()))
        .unwrap();
    assert_eq!(key["parent_child"], Value::Str("{15}".into()));
    assert_eq!(key["parent_parent"], Value::Str("{96}".into()));
    assert_eq!(key["child_child"], Value::Str("{410}".into()));
    drop(engine);

    // Model the preceding format's absence of physical catalog records, retaining its definitions and row data.
    let session = provider.open_session().unwrap();
    session.backend.begin_transaction().unwrap();
    for prefix in [
        "uqa.sql.catalog.tuple.v1:",
        "uqa.sql.catalog.current.v1:",
        "uqa.sql.catalog.constraint.",
    ] {
        for (key, _) in session.catalog.metadata_with_prefix(prefix).unwrap() {
            session.catalog.delete_metadata(&key).unwrap();
        }
    }
    session.backend.commit_transaction().unwrap();
    drop(session);

    for reopen in 0..3 {
        if reopen == 1 {
            store_first_format_foreign_keys(provider.as_ref());
        }
        let engine = Engine::from_persistent_provider(provider.clone()).unwrap();
        assert_eq!(engine.sql(query, &[]).unwrap().rows, expected);
        if reopen == 1 {
            engine
                .sql("INSERT INTO named_child VALUES ('x  ')", &[])
                .unwrap();
            for sql in [
                "INSERT INTO named_child VALUES ('missing')",
                "DELETE FROM padded_parent WHERE k='x'",
            ] {
                assert_eq!(
                    engine.sql(sql, &[]).unwrap_err().sqlstate(),
                    Some("23503"),
                    "{sql}"
                );
            }
            assert_eq!(
                engine
                    .sql(
                        "CREATE TABLE fresh_child(v name REFERENCES padded_parent(k))",
                        &[]
                    )
                    .unwrap_err()
                    .sqlstate(),
                Some("42804")
            );
        }
        if reopen >= 1 {
            let row = &engine
                .sql(
                    "SELECT pg_typeof(v)::text AS child_type, v::text AS value FROM named_child",
                    &[],
                )
                .unwrap()
                .rows[0];
            assert_eq!(row["child_type"], Value::Str("name".into()));
            assert_eq!(row["value"], Value::Str("x  ".into()));
            let row = &engine.sql("SELECT conpfeqop::text AS operator FROM pg_constraint WHERE conname='stored_reference'", &[]).unwrap().rows[0];
            assert_eq!(row["operator"], Value::Str("{1054}".into()));
        }
        assert_eq!(
            engine
                .sql("SELECT n FROM upgrade_relation", &[])
                .unwrap()
                .rows[0]["n"],
            uqa_core::Value::Int(3)
        );
        let session = provider.open_session().unwrap();
        assert_eq!(
            session
                .catalog
                .get_metadata("uqa.sql.catalog.constraint.format")
                .unwrap()
                .as_deref(),
            Some("2")
        );
        assert!(session
            .catalog
            .metadata_with_prefix("uqa.sql.catalog.constraint.pending:")
            .unwrap()
            .is_empty());
    }
}

/// Reconstruct both former physical tuples and a name-to-character reference admitted by that format.
fn store_first_format_foreign_keys(provider: &dyn PersistentStorageProvider) {
    let session = provider.open_session().unwrap();
    session.backend.begin_transaction().unwrap();
    let names = ["upgrade_reference", "stored_reference"]
        .map(|name| serde_json::to_value(Value::Str(name.into())).unwrap());
    let mut found = 0;
    for (key, value) in session
        .catalog
        .metadata_with_prefix("uqa.sql.catalog.tuple.v1:")
        .unwrap()
    {
        let mut record: serde_json::Value = serde_json::from_str(&value).unwrap();
        let fields = &mut record["payload"]["fields"];
        if names.contains(&fields["conname"]) {
            for column in ["conpfeqop", "conppeqop", "conffeqop"] {
                fields[column] = serde_json::to_value(Value::Null).unwrap();
            }
            session
                .catalog
                .set_metadata(&key, &record.to_string())
                .unwrap();
            found += 1;
        }
    }
    assert_eq!(found, names.len());
    let mut table = session
        .catalog
        .load_tables()
        .unwrap()
        .into_iter()
        .find(|table| table.relation == uqa_core::RelationIdentity::new("public", "named_child"))
        .unwrap();
    let mut columns: Vec<uqa_sql::ast::ColumnDef> =
        serde_json::from_str(&table.columns_json).unwrap();
    columns[0].ty = uqa_sql::ColumnType::Name;
    table.columns_json = serde_json::to_string(&columns).unwrap();
    session.catalog.save_table(&table).unwrap();
    session
        .catalog
        .set_metadata("uqa.sql.catalog.constraint.format", "1")
        .unwrap();
    session.backend.commit_transaction().unwrap();
}
