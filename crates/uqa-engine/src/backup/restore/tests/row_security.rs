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
fn restored_policies_keep_their_identities_expressions_roles_and_effects(
    #[case] provider: Provider,
) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        create_entries,
        alter_policies,
        policy_state,
    );
    let (before, initial_flags, initial_rows) = initial;
    let (after, changed_flags, changed_rows) = changed;
    assert_eq!(initial_rows, [Value::Int(2), Value::Int(3), Value::Int(4)]);
    assert_eq!(changed_rows, [Value::Int(2), Value::Int(4)]);
    assert_eq!(initial_flags[0]["enabled"], Value::Bool(true));
    assert_eq!(changed_flags[0]["enabled"], Value::Bool(true));
    assert_eq!(initial_flags[0]["forced"], Value::Bool(false));
    assert_eq!(changed_flags[0]["forced"], Value::Bool(true));
    assert_eq!(before.len(), 3);
    assert_eq!(after.len(), 3);
    assert_eq!(before[1], after[0]);
    assert_eq!(before[1]["name"], Value::Str("edits".into()));
    assert_eq!(
        before[1]["dependencies"],
        Value::Str("column id of table entries|column id of table entries".into())
    );
    assert_eq!(before[2]["name"], Value::Str("permitted".into()));
    assert_eq!(after[1]["name"], Value::Str("even_ids".into()));
    assert_eq!(before[2]["id"], after[1]["id"]);
    assert_eq!(
        before[2]["dependencies"],
        Value::Str("column id of table entries|column id of table permitted_ids".into())
    );
    assert_eq!(
        after[1]["dependencies"],
        Value::Str("column id of table entries|column entry_key of table permitted_keys".into())
    );
    assert_ne!(before[2]["qual"], after[1]["qual"]);
    assert_eq!(before[0]["name"], Value::Str("cap".into()));
    assert_eq!(after[2]["name"], Value::Str("upper_bound".into()));
    assert_ne!(before[0]["id"], after[2]["id"]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_correlated_policies_use_the_current_target_tuple(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        create_entries,
        alter_policies,
        policy_effects,
    );
    assert_eq!(initial, [Value::Int(2), Value::Int(3), Value::Int(4)]);
    assert_eq!(changed, [Value::Int(2), Value::Int(4)]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_policies_observe_the_trigger_row_descriptor_in_the_restored_session(
    #[case] provider: Provider,
) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE entries(id integer PRIMARY KEY, label text);
                 INSERT INTO entries VALUES (1,'original'),(2,'removed'),(3,'unchanged');
                 CREATE ROLE entry_writer;
                 GRANT INSERT, SELECT ON entries TO entry_writer;
                 CREATE FUNCTION rebuild_entry() RETURNS trigger LANGUAGE plpgsql AS $$
                     BEGIN RETURN ROW(NEW.id, NEW.label); END $$;
                 CREATE TRIGGER rebuild_entry BEFORE INSERT ON entries
                     FOR EACH ROW EXECUTE FUNCTION rebuild_entry();
                 CREATE FUNCTION observe_entry(modifier xid) RETURNS boolean LANGUAGE plpgsql AS $$
                     BEGIN RAISE NOTICE 'record modifier %', modifier; RETURN true; END $$;
                 ALTER TABLE entries ENABLE ROW LEVEL SECURITY;
                 CREATE POLICY writer ON entries TO entry_writer USING (true)
                     WITH CHECK (observe_entry(xmax))",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE entries SET label = 'updated' WHERE id = 1;
                 DELETE FROM entries WHERE id = 2;
                 CREATE OR REPLACE FUNCTION rebuild_entry() RETURNS trigger LANGUAGE plpgsql AS $$
                     BEGIN RETURN ROW(NEW.id, upper(NEW.label)); END $$;
                 INSERT INTO entries VALUES (4,'added')",
                &[],
            )
            .unwrap();
        },
        |db| {
            let rows = db
                .sql("SELECT label FROM entries ORDER BY id", &[])
                .unwrap();
            db.sql(
                "BEGIN; SELECT ROW(true); ROLLBACK; SET ROLE entry_writer",
                &[],
            )
            .unwrap();
            db.sql("BEGIN", &[]).unwrap();
            let probe = db
                .sql(
                    "INSERT INTO entries VALUES (8,'probe') RETURNING label",
                    &[],
                )
                .unwrap();
            let notices = db.take_sql_notices();
            db.sql("ROLLBACK; RESET ROLE", &[]).unwrap();
            assert_eq!(notices.len(), 1);
            assert_eq!(notices[0].message, "record modifier 1");
            rows.rows
                .into_iter()
                .chain(probe.rows)
                .map(|mut row| row.remove("label").unwrap())
                .collect::<Vec<_>>()
        },
    );
    assert_eq!(
        initial,
        ["original", "removed", "unchanged", "probe"].map(|s| Value::Str(s.into()))
    );
    assert_eq!(
        changed,
        ["updated", "unchanged", "ADDED", "PROBE"].map(|s| Value::Str(s.into()))
    );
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

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn reopening_a_database_keeps_its_policy_catalog_and_visible_rows(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("database");
    let initial = {
        let db = provider.open(&path);
        create_entries(&db);
        policy_state(&db)
    };
    let changed = {
        let db = provider.open(&path);
        assert_eq!(policy_state(&db), initial);
        alter_policies(&db);
        policy_state(&db)
    };
    assert_ne!(initial, changed);
    assert_eq!(policy_state(&provider.open(&path)), changed);
}

fn create_entries(db: &Engine) {
    db.sql(
        "CREATE TABLE entries(id integer PRIMARY KEY);
        INSERT INTO entries VALUES (1), (2), (3), (4), (5);
        CREATE TABLE permitted_ids(id integer PRIMARY KEY);
        INSERT INTO permitted_ids VALUES (2), (3), (4), (5);
        CREATE TABLE policy_bounds(id bigint PRIMARY KEY, ceiling integer);
        INSERT INTO policy_bounds VALUES (2, 5), (3, 5), (4, 5), (5, 5);
        CREATE ROLE entry_reader;
        GRANT SELECT, INSERT, UPDATE, DELETE ON entries TO entry_reader;
        GRANT SELECT ON permitted_ids, policy_bounds TO entry_reader;
        ALTER TABLE entries ENABLE ROW LEVEL SECURITY;
        CREATE POLICY permitted ON entries FOR SELECT TO entry_reader USING
            ((SELECT count(k.id) FROM permitted_ids k WHERE k.id = entries.id) > 0);
        CREATE POLICY cap ON entries AS RESTRICTIVE FOR SELECT USING
            (EXISTS (SELECT 1 FROM (permitted_ids p LEFT JOIN policy_bounds b ON p.id=b.id) j(key, bound_id, ceiling)
             WHERE j.key=entries.id AND j.key < j.ceiling));
        CREATE POLICY edits ON entries FOR UPDATE USING (id > 0) WITH CHECK (id <= 4)",
        &[],
    )
    .unwrap();
}

fn alter_policies(db: &Engine) {
    let invalid = db.sql(
        "ALTER POLICY permitted ON entries USING ((SELECT count(entries.id) FROM permitted_ids) > 0)",
        &[],
    ).unwrap_err();
    assert_eq!(invalid.sqlstate(), Some("42803"));
    db.sql(
        "DROP POLICY cap ON entries;
        DELETE FROM permitted_ids WHERE id IN (3, 5);
        ALTER POLICY permitted ON entries USING
            ((SELECT count(*) FILTER (WHERE k.id = entries.id) FROM permitted_ids k) > 0);
        ALTER POLICY permitted ON entries RENAME TO even_ids;
        CREATE POLICY upper_bound ON entries AS RESTRICTIVE FOR SELECT USING
            (EXISTS (SELECT 1 FROM (permitted_ids p FULL JOIN policy_bounds b USING (id)) j(key, ceiling)
             WHERE j.key=entries.id AND j.key <= j.ceiling));
        ALTER TABLE permitted_ids RENAME TO permitted_keys;
        ALTER TABLE permitted_keys RENAME COLUMN id TO entry_key;
        CREATE TABLE permitted_ids(id integer);
        GRANT SELECT ON permitted_ids TO entry_reader;
        ALTER TABLE entries FORCE ROW LEVEL SECURITY",
        &[],
    )
    .unwrap();
}

fn policy_state(db: &Engine) -> (Vec<ResultRow>, Vec<ResultRow>, Vec<Value>) {
    let policies = db.sql("SELECT oid::bigint AS id, polname::text AS name,
            polcmd::text AS command, polpermissive AS permissive, polroles::text AS roles,
            polqual::text AS qual_node, polwithcheck::text AS check_node,
            pg_get_expr(polqual, polrelid, true) AS pretty_qual,
            pg_get_expr(polqual, polrelid) AS qual, pg_get_expr(polwithcheck, polrelid) AS check_expr,
            (SELECT string_agg(pg_describe_object(d.refclassid,d.refobjid,d.refobjsubid), '|' ORDER BY d.refobjid,d.refobjsubid)
             FROM pg_catalog.pg_depend d WHERE d.classid='pg_policy'::regclass AND d.objid=p.oid AND d.deptype='n') AS dependencies
        FROM pg_catalog.pg_policy p WHERE polrelid='entries'::regclass ORDER BY polname", &[]).unwrap().rows;
    let flags = db
        .sql(
            "SELECT relrowsecurity AS enabled, relforcerowsecurity AS forced
        FROM pg_catalog.pg_class WHERE oid='entries'::regclass",
            &[],
        )
        .unwrap()
        .rows;
    assert_eq!(
        db.sql("DROP TABLE policy_bounds", &[])
            .unwrap_err()
            .sqlstate(),
        Some("2BP01")
    );
    db.sql("BEGIN; DROP TABLE policy_bounds CASCADE", &[])
        .unwrap();
    let surviving = db.sql("SELECT polname::text AS name FROM pg_policy WHERE polrelid='entries'::regclass ORDER BY polname", &[]).unwrap().rows;
    db.sql("ROLLBACK", &[]).unwrap();
    assert!(surviving.iter().map(|row| &row["name"]).eq(policies
        .iter()
        .filter(|row| row["permissive"] == Value::Bool(true))
        .map(|row| &row["name"])));
    (policies, flags, policy_effects(db))
}

fn policy_effects(db: &Engine) -> Vec<Value> {
    db.sql("SET ROLE entry_reader", &[]).unwrap();
    let visible: Vec<_> = db
        .sql("SELECT id FROM entries ORDER BY id", &[])
        .unwrap()
        .rows
        .into_iter()
        .map(|mut row| row.remove("id").unwrap())
        .collect();
    db.sql("BEGIN", &[]).unwrap();
    let updated: Vec<_> = db
        .sql(
            "WITH updated AS (UPDATE entries AS e SET id=e.id RETURNING e.id) SELECT id FROM updated ORDER BY id",
            &[],
        )
        .unwrap()
        .rows
        .into_iter()
        .map(|mut row| row.remove("id").unwrap())
        .collect();
    assert_eq!(updated, visible);
    assert!(db
        .sql("DELETE FROM entries WHERE id=2 RETURNING id", &[])
        .unwrap()
        .rows
        .is_empty());
    db.sql("ROLLBACK", &[]).unwrap();
    for sql in [
        "INSERT INTO entries VALUES (99)",
        "UPDATE entries SET id=6 WHERE id=2",
        "MERGE INTO entries t USING (VALUES (2)) s(id) ON t.id=s.id WHEN MATCHED THEN DELETE",
    ] {
        assert_eq!(
            db.sql(sql, &[]).unwrap_err().sqlstate(),
            Some("42501"),
            "{sql}"
        );
    }
    db.sql("RESET ROLE", &[]).unwrap();
    visible
}
