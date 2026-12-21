//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;

use uqa_core::Value;
use uqa_sql::schema::columns::SystemAttribute;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn rule_source_attributes_follow_incremental_changes(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE events(id int);
                 CREATE TABLE inventory(id int);
                 CREATE TABLE entries(value text);
                 CREATE RULE retained AS ON UPDATE TO events DO ALSO
                    INSERT INTO entries SELECT tableoid::text FROM inventory;
                 CREATE RULE removed AS ON UPDATE TO events DO ALSO
                    INSERT INTO entries SELECT xmin::text FROM inventory;
                 CREATE RULE revised AS ON UPDATE TO events DO ALSO
                    INSERT INTO entries SELECT i.id::text FROM inventory i;",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "ALTER TABLE inventory RENAME COLUMN id TO item;
                 DROP RULE removed ON events;
                 CREATE OR REPLACE RULE revised AS ON UPDATE TO events DO ALSO
                    INSERT INTO entries SELECT i.ctid::text FROM inventory i;
                 CREATE RULE added AS ON UPDATE TO events DO ALSO
                    INSERT INTO entries SELECT i.item::text FROM inventory i;",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "SELECT r.rulename::text AS rule_name, d.refobjsubid::integer AS attribute
                 FROM pg_depend d
                 JOIN pg_rewrite r ON d.classid='pg_rewrite'::regclass AND d.objid=r.oid
                 WHERE d.refclassid='pg_class'::regclass AND d.refobjid='inventory'::regclass
                 ORDER BY 1",
                &[],
            )
            .unwrap()
            .rows
        },
    );
    let fixed = |attribute: SystemAttribute| Value::Int(i64::from(attribute as i16));
    assert_eq!(initial.len(), 3);
    assert_eq!(changed.len(), 3);
    assert_eq!(
        initial[0]["attribute"],
        fixed(SystemAttribute::InsertingTransaction)
    );
    assert_eq!(initial[1], changed[1]);
    assert_eq!(initial[1]["attribute"], fixed(SystemAttribute::TableOID));
    assert_eq!(initial[2]["attribute"], Value::Int(1));
    assert_eq!(changed[0]["attribute"], initial[2]["attribute"]);
    assert_eq!(
        changed[2]["attribute"],
        fixed(SystemAttribute::TupleLocation)
    );
}
