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

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn parameter_privileges_preserve_issued_grants_after_membership_removal(
    #[case] provider: Provider,
) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "CREATE ROLE issuer; CREATE ROLE alternate; CREATE ROLE recipient;
                 SELECT lo_create(27213);
                 GRANT SET ON PARAMETER work_mem TO issuer, alternate WITH GRANT OPTION;
                 GRANT SELECT ON LARGE OBJECT 27213 TO issuer, alternate WITH GRANT OPTION;
                 SET ROLE issuer;
                 GRANT SET ON PARAMETER work_mem TO recipient;
                 GRANT SELECT ON LARGE OBJECT 27213 TO recipient;
                 RESET ROLE; GRANT alternate TO issuer",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "REVOKE SET ON PARAMETER work_mem FROM issuer RESTRICT;
                 REVOKE SELECT ON LARGE OBJECT 27213 FROM issuer CASCADE;
                 REVOKE alternate FROM issuer;
                 REVOKE SET ON PARAMETER work_mem FROM alternate RESTRICT;
                 REVOKE SELECT ON LARGE OBJECT 27213 FROM alternate RESTRICT",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine.sql(
            "SELECT paracl::text AS parameter_acl, lomacl::text AS object_acl,
                    has_parameter_privilege('issuer','work_mem','SET WITH GRANT OPTION') AS parameter_option,
                    has_largeobject_privilege('issuer',27213,'SELECT WITH GRANT OPTION') AS object_option,
                    has_parameter_privilege('recipient','work_mem','SET') AS parameter_access,
                    has_largeobject_privilege('recipient',27213,'SELECT') AS object_access
               FROM pg_parameter_acl, pg_largeobject_metadata WHERE parname='work_mem' AND pg_largeobject_metadata.oid=27213",
            &[],
        ).unwrap().rows.remove(0)
        },
    );
    for column in ["parameter_option", "object_option"] {
        assert_eq!(before[column], Value::Bool(true));
        assert_eq!(after[column], Value::Bool(false));
    }
    for column in ["parameter_access", "object_access"] {
        assert_eq!(before[column], Value::Bool(true));
        assert_eq!(after[column], Value::Bool(true));
    }
    assert_eq!(
        after["parameter_acl"],
        Value::Str("{uqa=sA/uqa,recipient=s/issuer}".into())
    );
    assert_eq!(
        after["object_acl"],
        Value::Str("{uqa=rw/uqa,recipient=r/issuer}".into())
    );
}

#[rstest::rstest]
#[case::grantee(false)]
#[case::grantor(true)]
fn parameter_privileges_reject_replaced_roles_before_activation(
    #[case] grantor: bool,
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    use super::providers::{capture_provider, capture_provider_since, destination};
    use super::{assert_unusable, capture, repository, Engine, RestoreOptions, StorageReadControl};
    let directory = tempfile::tempdir().unwrap();
    let repository = repository(&directory.path().join("repository"));
    let source = provider.open(&directory.path().join("source"));
    source
        .sql(
            "CREATE ROLE saved_issuer; CREATE ROLE saved_reader;
             GRANT SET ON PARAMETER work_mem TO saved_issuer WITH GRANT OPTION;
             SET ROLE saved_issuer; GRANT SET ON PARAMETER work_mem TO saved_reader; RESET ROLE",
            &[],
        )
        .unwrap();
    let parent = capture(&source, &repository, None);
    let reader = source
        .durable
        .roles
        .read()
        .get("saved_reader")
        .unwrap()
        .identity();
    let mut row = source
        .durable
        .parameter_grants
        .read()
        .get("work_mem")
        .unwrap()
        .clone();
    let path = row.acl.iter_mut().find(|e| e.role == Some(reader)).unwrap();
    if grantor {
        path.grantor.object_id = reader.object_id;
    } else {
        path.role.as_mut().unwrap().object_id = path.grantor.object_id;
    }
    let expected = "missing or replaced role incarnation";
    let (full, child) = if let Some(persistent) = source.storage.provider.clone() {
        drop(source);
        let session = persistent.open_session().unwrap();
        uqa_execution::catalog::security::parameters::persist(
            session.catalog.as_ref(),
            "work_mem",
            Some(&row),
        )
        .unwrap();
        drop(session);
        let roots = (
            capture_provider(persistent.as_ref(), &repository),
            capture_provider_since(persistent.as_ref(), &repository, Some(parent.backup())),
        );
        let error = Engine::from_persistent_provider(persistent)
            .err()
            .expect("invalid catalog opened");
        assert!(error.to_string().contains(expected), "{error}");
        roots
    } else {
        source
            .durable
            .parameter_grants
            .write()
            .insert("work_mem".into(), row)
            .unwrap();
        (
            capture(&source, &repository, None),
            capture(&source, &repository, Some(parent.backup())),
        )
    };
    let control = StorageReadControl::with_limit(32 << 20);
    for (name, root) in [("full", full), ("incremental", child)] {
        let target = directory.path().join(name);
        let job = Engine::new()
            .begin_restore(
                &repository,
                root.backup(),
                destination(provider, &target),
                RestoreOptions::new(16 << 20, 8 << 20),
                &control,
            )
            .unwrap();
        assert_unusable(job, expected);
        assert!(!target.exists());
        assert_eq!(control.memory().used(), 0);
    }
}
