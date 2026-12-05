//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::{tests::providers::Provider, Engine};
use uqa_core::Value;
use uqa_sql::ResultRow;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn reassign_owned_preserves_catalog_identities_and_grants_through_incremental_restore(
    #[case] provider: Provider,
) {
    let (before, after) =
        compare_full_and_incremental_restores(provider, setup, transfer, ownership);
    let (initial_relations, initial_grants, initial_defaults) = before;
    let (changed_relations, changed_grants, changed_defaults) = after;
    assert_eq!(initial_defaults, changed_defaults);
    assert_eq!(initial_defaults.len(), 1);
    assert_eq!(
        initial_defaults[0]["owner"],
        Value::Str("original_owner".into())
    );
    assert_eq!(initial_grants[0]["reader"], Value::Bool(true));
    assert_eq!(changed_grants[0]["reader"], Value::Bool(true));
    assert_eq!(
        initial_grants[0]["owner"],
        Value::Str("original_owner".into())
    );
    assert_eq!(changed_grants[0]["owner"], Value::Str("next_owner".into()));
    assert_eq!(
        changed_grants[0]["acl"],
        Value::Str("{next_owner=rw/next_owner,backup_reader=r/next_owner}".into())
    );
    let relation = |rows: &[ResultRow], name: &str| {
        rows.iter()
            .find(|row| row["name"] == Value::Str(name.to_owned()))
            .cloned()
    };
    for name in ["entries", "entries_id_seq", "entries_pkey", "visible"] {
        let original = relation(&initial_relations, name).unwrap();
        let changed = relation(&changed_relations, name).unwrap();
        assert_eq!(original["id"], changed["id"], "{name}");
        assert_eq!(
            original["owner"],
            Value::Str("original_owner".into()),
            "{name}"
        );
        assert_eq!(changed["owner"], Value::Str("next_owner".into()), "{name}");
    }
    assert!(relation(&initial_relations, "discarded").is_some());
    assert!(relation(&changed_relations, "discarded").is_none());
    assert!(relation(&initial_relations, "added").is_none());
    assert_eq!(
        relation(&changed_relations, "added").unwrap()["owner"],
        Value::Str("next_owner".into())
    );
}

fn setup(engine: &Engine) {
    engine
        .sql(
            "CREATE ROLE original_owner; CREATE ROLE next_owner; CREATE ROLE backup_reader;
         CREATE SCHEMA transferred AUTHORIZATION original_owner;
         SET ROLE original_owner;
         CREATE TABLE transferred.entries(id bigserial PRIMARY KEY, amount integer);
         CREATE VIEW transferred.visible AS SELECT amount FROM transferred.entries;
         CREATE TABLE transferred.discarded(id integer);
         INSERT INTO transferred.entries(amount) VALUES (12);
         GRANT SELECT (amount) ON transferred.entries TO backup_reader;
         SELECT lo_create(30001); GRANT SELECT ON LARGE OBJECT 30001 TO backup_reader;
         ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO backup_reader;
         RESET ROLE",
            &[],
        )
        .unwrap();
}

fn transfer(engine: &Engine) {
    let original = ownership(engine);
    engine
        .sql(
            "BEGIN; REASSIGN OWNED BY original_owner TO next_owner; ROLLBACK",
            &[],
        )
        .unwrap();
    assert_eq!(ownership(engine), original);
    engine
        .sql(
            "REASSIGN OWNED BY original_owner TO next_owner; SET ROLE next_owner;
         DROP TABLE transferred.discarded; CREATE TABLE transferred.added(v integer); RESET ROLE",
            &[],
        )
        .unwrap();
}

fn ownership(engine: &Engine) -> (Vec<ResultRow>, Vec<ResultRow>, Vec<ResultRow>) {
    let rows = |query| engine.sql(query, &[]).unwrap().rows;
    (
        rows("SELECT c.oid::text AS id, c.relname::text AS name, pg_get_userbyid(c.relowner)::text AS owner
              FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='transferred' ORDER BY name"),
        rows("SELECT pg_get_userbyid(lomowner)::text AS owner,lomacl::text AS acl,
              has_column_privilege('backup_reader','transferred.entries','amount','SELECT') AS reader
              FROM pg_largeobject_metadata WHERE oid=30001"),
        rows("SELECT pg_get_userbyid(defaclrole)::text AS owner,defaclacl::text AS acl FROM pg_default_acl ORDER BY owner"),
    )
}
