//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::RelationIdentity;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn builtin_catalog_grants_restore_the_visible_relation_and_attribute_versions(
    #[case] provider: Provider,
) {
    use uqa_sql::catalog::{BootstrapRelationTuple, SystemRelation};
    let relation = SystemRelation::at("pg_catalog", "pg_namespace").unwrap();
    let row = BootstrapRelationTuple::for_oid(relation.oid()).unwrap();
    let number = |name| {
        let index = (0..)
            .map_while(|i| row.attribute_name(i))
            .position(|col| col == name)
            .unwrap();
        i16::try_from(index + 1).unwrap()
    };
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "BEGIN; CREATE ROLE table_writer; CREATE ROLE column_writer;
                GRANT UPDATE(nspowner) ON pg_catalog.pg_namespace TO column_writer; COMMIT;
                BEGIN; GRANT UPDATE ON pg_catalog.pg_namespace TO table_writer;
                GRANT UPDATE(nspname) ON pg_catalog.pg_namespace TO column_writer; ROLLBACK",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "GRANT UPDATE ON pg_catalog.pg_namespace TO table_writer;
                GRANT UPDATE(nspname) ON pg_catalog.pg_namespace TO column_writer;
                REVOKE UPDATE(nspowner) ON pg_catalog.pg_namespace FROM column_writer",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            let snapshot = engine.catalog_read_view();
            let catalog = &snapshot.snapshot().definitions;
            let authority = &catalog.system_relation_security;
            let positions = [
                None,
                Some(number("nspname")),
                Some(number("nspowner")),
                Some(number("oid")),
            ]
            .map(|attnum| row.visible_location(attnum, authority).unwrap());
            let result = engine.sql("SELECT has_table_privilege('table_writer','pg_catalog.pg_namespace','UPDATE') AS t,
                has_column_privilege('column_writer','pg_catalog.pg_namespace','nspname','UPDATE') AS n,
                has_column_privilege('column_writer','pg_catalog.pg_namespace','nspowner','UPDATE') AS o", &[]).unwrap();
            let privileges =
                ["t", "n", "o"].map(|field| result.rows[0][field] == uqa_core::Value::Bool(true));
            let relation_acl = engine
                .sql(
                    "SELECT relacl::text LIKE '%table_writer=w/%' AS recorded FROM pg_class
                 WHERE oid = 'pg_catalog.pg_namespace'::regclass",
                    &[],
                )
                .unwrap();
            let column_acls = engine
                .sql(
                    "SELECT coalesce(attacl::text LIKE '%column_writer=w/%', false) AS recorded
                 FROM pg_attribute WHERE attrelid = 'pg_catalog.pg_namespace'::regclass
                 AND attname IN ('nspname','nspowner') ORDER BY attnum",
                    &[],
                )
                .unwrap();
            assert_eq!(relation_acl.rows.len(), 1);
            assert_eq!(column_acls.rows.len(), 2);
            let recorded = [
                &relation_acl.rows[0],
                &column_acls.rows[0],
                &column_acls.rows[1],
            ]
            .map(|row| row["recorded"] == uqa_core::Value::Bool(true));
            (positions, privileges, recorded)
        },
    );
    assert_eq!(initial.1, [false, false, true]);
    assert_eq!(changed.1, [false, true, false]);
    assert_eq!(initial.2, [false, false, true]);
    assert_eq!(changed.2, [true, true, false]);
    assert_eq!(initial.0[0].block(), 0);
    assert_eq!(initial.0[1].block(), 0);
    assert_ne!(initial.0[2].block(), 0);
    for i in 0..3 {
        assert_ne!(initial.0[i], changed.0[i]);
        assert_ne!(changed.0[i].block(), 0);
    }
    assert_eq!(initial.0[3], changed.0[3]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn view_and_foreign_table_grants_restore_the_same_row_versions(#[case] provider: Provider) {
    let view = RelationIdentity::new("public", "saved_view");
    let foreign = RelationIdentity::new("public", "remote_values");
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "CREATE ROLE viewer; CREATE TABLE vals(v integer);
                CREATE VIEW saved_view AS SELECT v FROM vals;
                CREATE SERVER source FOREIGN DATA WRAPPER memory_fdw;
                CREATE FOREIGN TABLE remote_values(v integer) SERVER source",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "GRANT SELECT(v) ON saved_view TO viewer;
                GRANT SELECT ON remote_values TO viewer",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            let snapshot = engine.catalog_read_view();
            let catalog = &snapshot.snapshot().definitions;
            let view = catalog.views[&view].security.tuple_locations.clone();
            let foreign = catalog.foreign_table_security[&foreign]
                .tuple_locations
                .clone();
            assert_ne!(view.relation.unwrap(), foreign.relation.unwrap());
            assert_ne!(view.columns["v"], foreign.columns["v"]);
            (view, foreign)
        },
    );
    assert_eq!(before.0.relation, after.0.relation);
    assert_ne!(before.0.columns["v"], after.0.columns["v"]);
    assert_ne!(before.1.relation, after.1.relation);
    assert_eq!(before.1.columns["v"], after.1.columns["v"]);
}
