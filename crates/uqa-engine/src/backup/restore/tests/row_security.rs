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
fn restored_policy_declarations_follow_their_owning_schema(#[case] provider: Provider) {
    let catalog = |db: &Engine| {
        db.sql(
            "SELECT v.schemaname::text AS namespace, v.policyname::text AS policy,
                    v.permissive, v.cmd, v.roles::text AS roles, v.qual, v.with_check,
                    p.oid::bigint AS id, p.polqual::text AS qual_node, p.polwithcheck::text AS check_node
             FROM pg_catalog.pg_policies v
             JOIN pg_catalog.pg_namespace n ON n.nspname=v.schemaname
             JOIN pg_catalog.pg_class c ON c.relnamespace=n.oid AND c.relname=v.tablename
             JOIN pg_catalog.pg_policy p ON p.polrelid=c.oid AND p.polname=v.policyname
             WHERE v.tablename='entries' AND v.schemaname IN ('east','west')
             ORDER BY v.schemaname, v.policyname",
            &[],
        )
        .unwrap()
        .rows
    };
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE SCHEMA east; CREATE SCHEMA west; CREATE ROLE entry_reader;
                 CREATE TABLE east.entries (qty integer); CREATE TABLE west.entries (qty integer);
                 CREATE POLICY visible ON east.entries FOR SELECT USING (qty > 0);
                 CREATE POLICY visible ON west.entries FOR UPDATE TO entry_reader
                     USING (qty < 8) WITH CHECK (qty < 9);
                 CREATE POLICY retired ON west.entries AS RESTRICTIVE FOR SELECT USING (qty > 1)",
                &[],
            )
            .unwrap();
        },
        |db| {
            let before = catalog(db);
            db.sql(
                "BEGIN; DROP POLICY visible ON east.entries;
                 ALTER POLICY visible ON west.entries RENAME TO temporary_name; ROLLBACK",
                &[],
            )
            .unwrap();
            assert_eq!(catalog(db), before);
            db.sql(
                "DROP POLICY retired ON west.entries; ALTER TABLE west.entries RENAME COLUMN qty TO quantity;
                 ALTER POLICY visible ON west.entries USING (quantity < 7);
                 ALTER POLICY visible ON west.entries RENAME TO revised;
                 CREATE POLICY added ON west.entries FOR DELETE TO entry_reader USING (quantity = 0)",
                &[],
            )
            .unwrap();
        },
        catalog,
    );
    assert_eq!(initial.len(), 3);
    assert_eq!(changed.len(), 3);
    assert_eq!(initial[0], changed[0]);
    assert_eq!(initial[0]["namespace"], Value::Str("east".into()));
    assert_eq!(initial[0]["policy"], initial[2]["policy"]);
    assert_ne!(initial[0]["id"], initial[2]["id"]);
    assert_eq!(initial[1]["permissive"], Value::Str("RESTRICTIVE".into()));
    assert_eq!(changed[1]["cmd"], Value::Str("DELETE".into()));
    assert_eq!(changed[1]["policy"], Value::Str("added".into()));
    assert_ne!(initial[1]["id"], changed[1]["id"]);
    assert_eq!(initial[2]["id"], changed[2]["id"]);
    assert_eq!(changed[2]["policy"], Value::Str("revised".into()));
    assert_eq!(changed[2]["roles"], Value::Str("{entry_reader}".into()));
    assert_eq!(changed[2]["qual"], Value::Str("(quantity < 7)".into()));
    assert_eq!(
        changed[2]["with_check"],
        Value::Str("(quantity < 9)".into())
    );
    assert_ne!(initial[2]["qual_node"], changed[2]["qual_node"]);
    assert_eq!(initial[2]["check_node"], changed[2]["check_node"]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn reassign_owned_transfers_the_table_and_preserves_the_policy_recipient(
    #[case] provider: Provider,
) {
    let state = |db: &Engine| {
        db.sql(
            "SELECT pg_get_userbyid(c.relowner)::text AS owner, c.oid::text AS relation_id,
                    p.oid::text AS policy_id, pg_get_userbyid(d.refobjid)::text AS recipient
             FROM pg_class c JOIN pg_policy p ON p.polrelid=c.oid
             JOIN pg_shdepend d ON d.classid='pg_policy'::regclass AND d.objid=p.oid
                 AND d.refclassid='pg_authid'::regclass
             WHERE c.oid='ledger'::regclass AND p.polname='visible'",
            &[],
        )
        .unwrap()
        .rows
    };
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE ROLE prior_owner; CREATE ROLE next_owner; CREATE TABLE ledger(n integer);
                 ALTER TABLE ledger OWNER TO prior_owner;
                 CREATE POLICY visible ON ledger TO prior_owner USING (n>0)",
                &[],
            )
            .unwrap();
        },
        |db| {
            let original = state(db);
            db.sql(
                "BEGIN; REASSIGN OWNED BY prior_owner TO next_owner; ROLLBACK",
                &[],
            )
            .unwrap();
            assert_eq!(state(db), original);
            db.sql("REASSIGN OWNED BY prior_owner TO next_owner", &[])
                .unwrap();
        },
        state,
    );
    assert_eq!(before.len(), 1);
    assert_eq!(after.len(), 1);
    let original = &before[0];
    let transferred = &after[0];
    assert_eq!(original["owner"], Value::Str("prior_owner".into()));
    assert_eq!(transferred["owner"], Value::Str("next_owner".into()));
    assert_eq!(original["recipient"], Value::Str("prior_owner".into()));
    for column in ["relation_id", "policy_id", "recipient"] {
        assert_eq!(transferred[column], original[column], "{column}");
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_policies_keep_role_dependencies_after_drop_owned(#[case] provider: Provider) {
    let members = |db: &Engine| {
        db.sql("SELECT p.polname::text || '/' || coalesce(r.rolname::text,'PUBLIC') AS member,
                p.polroles::text AS recipients, pg_describe_object(d.classid,d.objid,d.objsubid) AS description
            FROM pg_policy p LEFT JOIN pg_shdepend d ON d.classid='pg_policy'::regclass
                AND d.objid=p.oid AND d.refclassid='pg_authid'::regclass
            LEFT JOIN pg_roles r ON r.oid=d.refobjid
            WHERE p.polrelid='ledger'::regclass ORDER BY 1", &[]).unwrap().rows
    };
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE ROLE departing; CREATE ROLE staying; CREATE TABLE ledger(n integer);
                CREATE POLICY everyone ON ledger TO PUBLIC USING (true);
                CREATE POLICY kept ON ledger TO departing, staying, departing USING (true);
                CREATE POLICY removed ON ledger TO departing USING (true)",
                &[],
            )
            .unwrap();
        },
        |db| {
            assert_eq!(
                db.sql("DROP ROLE departing", &[]).unwrap_err().sqlstate(),
                Some("2BP01")
            );
            let original = members(db);
            db.sql("BEGIN; DROP OWNED BY departing; ROLLBACK", &[])
                .unwrap();
            assert_eq!(members(db), original);
            db.sql(
                "DROP OWNED BY departing; DROP ROLE departing;
                CREATE POLICY added ON ledger TO staying USING (false)",
                &[],
            )
            .unwrap();
        },
        members,
    );
    let memberships = |rows: Vec<ResultRow>| {
        rows.into_iter()
            .map(|mut row| row.remove("member").unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        before[1]["description"],
        Value::Str("policy kept on table ledger".into())
    );
    assert_ne!(before[1]["recipients"], after[2]["recipients"]);
    assert_eq!(
        memberships(before),
        [
            "everyone/PUBLIC",
            "kept/departing",
            "kept/departing",
            "kept/staying",
            "removed/departing"
        ]
        .map(|s| Value::Str(s.into()))
    );
    assert_eq!(
        memberships(after),
        ["added/staying", "everyone/PUBLIC", "kept/staying"].map(|s| Value::Str(s.into()))
    );
}
