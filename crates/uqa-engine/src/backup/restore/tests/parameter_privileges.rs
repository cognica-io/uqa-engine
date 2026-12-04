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
fn parameter_privileges_survive_full_and_incremental_restore(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(
                "CREATE ROLE backup_reader CREATEDB NOBYPASSRLS;
                 GRANT SET ON PARAMETER lo_compat_privileges TO backup_reader WITH GRANT OPTION;
                 GRANT SET ON PARAMETER backup_acl.retired TO backup_reader;
                 GRANT ALTER SYSTEM ON PARAMETER backup_acl.kept TO backup_reader;
                 CREATE VIEW saved_parameter_access AS
                   SELECT has_parameter_privilege('backup_reader', 'lo_compat_privileges', 'SET') AS allowed",
                &[],
            ).unwrap();
        },
        |engine| {
            engine
                .sql(
                    "ALTER ROLE backup_reader NOCREATEDB BYPASSRLS;
                 GRANT ALTER SYSTEM ON PARAMETER lo_compat_privileges TO backup_reader;
                 REVOKE SET ON PARAMETER lo_compat_privileges FROM backup_reader;
                 REVOKE SET ON PARAMETER backup_acl.retired FROM backup_reader;
                 GRANT SET ON PARAMETER backup_acl.added TO backup_reader",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            let rows = engine.sql(
                "SELECT oid, parname, paracl::text AS acl FROM pg_parameter_acl ORDER BY parname",
                &[],
            ).unwrap().rows;
            let edges = engine.sql(
                "SELECT d.dbid, pg_describe_object(d.classid, d.objid, d.objsubid) AS object,
                        r.rolname AS role, d.deptype
                 FROM pg_shdepend d JOIN pg_roles r ON d.refobjid = r.oid
                 WHERE d.classid = 'pg_parameter_acl'::regclass AND d.refclassid = 'pg_authid'::regclass
                 ORDER BY object, role",
                &[],
            ).unwrap().rows;
            let access = engine
                .sql("SELECT allowed FROM saved_parameter_access", &[])
                .unwrap()
                .rows[0]["allowed"]
                .clone();
            engine.sql("SET ROLE backup_reader", &[]).unwrap();
            let error = engine
                .sql("SET lo_compat_privileges = on", &[])
                .err()
                .map(|error| {
                    error
                        .sqlstate()
                        .expect("SET failure has SQLSTATE")
                        .to_owned()
                });
            engine
                .sql("RESET ROLE; RESET lo_compat_privileges", &[])
                .unwrap();
            let role = engine.sql(
                "SELECT rolcreatedb, rolbypassrls FROM pg_roles WHERE rolname = 'backup_reader'",
                &[],
            ).unwrap().rows.remove(0);
            (rows, edges, access, error, role)
        },
    );
    let (original, original_edges, original_access, original_error, original_role) = before;
    let (changed, changed_edges, changed_access, changed_error, changed_role) = after;
    assert_eq!(original.len(), 3);
    assert_eq!(changed.len(), 3);
    assert_eq!(original[0], changed[1]);
    assert_eq!(
        original[1]["parname"],
        Value::Str("backup_acl.retired".into())
    );
    assert_eq!(changed[0]["parname"], Value::Str("backup_acl.added".into()));
    assert_eq!(original[2]["oid"], changed[2]["oid"]);
    assert_ne!(original[2]["acl"], changed[2]["acl"]);
    assert_eq!(original_edges.len(), 3);
    assert_eq!(changed_edges.len(), 3);
    assert_eq!(original_access, Value::Bool(true));
    assert_eq!(changed_access, Value::Bool(false));
    assert_eq!(original_error, None);
    assert_eq!(changed_error.as_deref(), Some("42501"));
    assert_eq!(original_role["rolcreatedb"], Value::Bool(true));
    assert_eq!(original_role["rolbypassrls"], Value::Bool(false));
    assert_eq!(changed_role["rolcreatedb"], Value::Bool(false));
    assert_eq!(changed_role["rolbypassrls"], Value::Bool(true));
}
