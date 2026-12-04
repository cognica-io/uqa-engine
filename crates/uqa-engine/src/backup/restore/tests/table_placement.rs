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
fn restored_tables_keep_declared_and_inherited_access_methods(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE SCHEMA placement;
                CREATE TABLE placement.parent(i integer) PARTITION BY RANGE(i) USING heap;
                CREATE TABLE placement.first PARTITION OF placement.parent FOR VALUES FROM (0) TO (10);
                CREATE TABLE placement.replaced(i integer) PARTITION BY RANGE(i);
                CREATE TABLE placement.removed(i integer) TABLESPACE pg_default;
                CREATE FUNCTION placement.create_probe() RETURNS pg_catalog.void LANGUAGE plpgsql AS $$
                    BEGIN
                        CREATE TABLE placement.probe PARTITION OF placement.parent
                            FOR VALUES FROM (100) TO (200) PARTITION BY RANGE(i);
                    END $$;
                INSERT INTO placement.parent VALUES (1)", &[]).unwrap();
        },
        |db| {
            db.sql("DROP TABLE placement.removed;
                DROP TABLE placement.replaced;
                CREATE TABLE placement.replaced(i integer) PARTITION BY RANGE(i) USING heap;
                CREATE TABLE placement.second PARTITION OF placement.parent FOR VALUES FROM (10) TO (20) PARTITION BY RANGE(i);
                CREATE TABLE placement.leaf PARTITION OF placement.second FOR VALUES FROM (10) TO (20);
                INSERT INTO placement.parent VALUES (11)", &[]).unwrap();
        },
        |db| {
            db.sql("BEGIN", &[]).unwrap();
            let created = db
                .sql("SELECT placement.create_probe() AS result", &[])
                .unwrap();
            assert_eq!(created.value_at(0, 0), Some(&Value::Void));
            let child = db.sql("SELECT relam::bigint FROM pg_catalog.pg_class WHERE oid = 'placement.probe'::regclass", &[]).unwrap();
            let heap = uqa_sql::catalog::access_methods::HEAP.oid;
            assert_eq!(child.value_at(0, 0), Some(&Value::Int(i64::from(heap.0))));
            db.sql("ROLLBACK", &[]).unwrap();
            let relations = db.sql("SELECT c.relname::text AS name, c.relkind::text AS kind, c.relam::bigint AS method, c.reltablespace::bigint AS space
                FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
                WHERE n.nspname='placement' ORDER BY c.relname", &[]).unwrap().rows;
            let values = db
                .sql("SELECT i FROM placement.parent ORDER BY i", &[])
                .unwrap()
                .rows;
            (relations, values)
        },
    );
    let (initial_relations, initial_values) = initial;
    let (changed_relations, changed_values) = changed;
    let heap = Value::Int(i64::from(uqa_sql::catalog::access_methods::HEAP.oid.0));
    assert_eq!(initial_relations.len(), 4);
    assert_eq!(initial_relations[3]["name"], Value::Str("replaced".into()));
    assert_eq!(initial_relations[3]["method"], Value::Int(0));
    assert_eq!(changed_relations.len(), 5);
    assert_eq!(changed_relations[4]["name"], Value::Str("second".into()));
    assert_eq!(changed_relations[4]["kind"], Value::Str("p".into()));
    for row in &changed_relations {
        assert_eq!(row["method"], heap);
        assert_eq!(row["space"], Value::Int(0));
        assert_ne!(row["name"], Value::Str("removed".into()));
    }
    assert_eq!(initial_values.len(), 1);
    assert_eq!(initial_values[0]["i"], Value::Int(1));
    assert_eq!(changed_values.len(), 2);
    assert_eq!(changed_values[1]["i"], Value::Int(11));
}
