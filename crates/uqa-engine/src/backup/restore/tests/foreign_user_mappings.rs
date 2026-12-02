//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{providers::compare_full_and_incremental_restores, Engine, Value};
use crate::tests::providers::Provider;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn full_and_incremental_restores_keep_user_mapping_identities_options_and_visibility(
    #[case] provider: Provider,
) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE ROLE mapped_user; CREATE ROLE next_user;
                CREATE FOREIGN DATA WRAPPER mapping_fdw;
                CREATE SERVER mapping_server FOREIGN DATA WRAPPER mapping_fdw;
                GRANT USAGE ON FOREIGN SERVER mapping_server TO mapped_user;
                CREATE USER MAPPING FOR mapped_user SERVER mapping_server OPTIONS (remote_name 'first', route 'east');
                CREATE USER MAPPING FOR PUBLIC SERVER mapping_server OPTIONS (remote_name 'public')", &[]).unwrap();
        },
        |db| {
            db.sql("ALTER USER MAPPING FOR mapped_user SERVER mapping_server OPTIONS (SET route 'west', DROP remote_name, ADD extra 'new');
                DROP USER MAPPING FOR PUBLIC SERVER mapping_server;
                CREATE USER MAPPING FOR next_user SERVER mapping_server OPTIONS (remote_name 'next');
                REVOKE USAGE ON FOREIGN SERVER mapping_server FROM mapped_user", &[]).unwrap();
        },
        |db: &Engine| {
            let query = "SELECT umid, srvid, umuser, usename, umoptions::text AS options FROM pg_user_mappings WHERE srvname='mapping_server' ORDER BY umid";
            let private = db.sql(query, &[]).unwrap().rows;
            db.sql("SET ROLE mapped_user", &[]).unwrap();
            let public = db.sql(query, &[]).unwrap().rows;
            db.sql("RESET ROLE", &[]).unwrap();
            (private, public)
        },
    );
    assert_eq!(initial.0.len(), 2);
    assert_eq!(changed.0.len(), 2);
    assert_eq!(initial.0[0]["umid"], changed.0[0]["umid"]);
    assert_ne!(initial.0[1]["umid"], changed.0[1]["umid"]);
    assert_eq!(initial.0[0]["usename"], Value::Str("mapped_user".into()));
    assert_eq!(changed.0[1]["usename"], Value::Str("next_user".into()));
    assert_eq!(initial.1[0]["options"], initial.0[0]["options"]);
    assert_eq!(initial.1[1]["options"], Value::Null);
    assert_eq!(
        changed.0[0]["options"],
        Value::Str("{route=west,extra=new}".into())
    );
    assert!(changed.1.iter().all(|row| row["options"] == Value::Null));
}

#[derive(Clone, Copy, Debug)]
enum MappingReference {
    RetiredServer,
    ConflictingServer,
    MissingMappedRole,
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restore_distinguishes_retired_server_references_from_inconsistent_live_identities(
    #[case] provider: Provider,
    #[values(
        MappingReference::RetiredServer,
        MappingReference::ConflictingServer,
        MappingReference::MissingMappedRole
    )]
    reference: MappingReference,
) {
    use super::foreign_bindings::{assert_rejected, begin_provider};
    use super::providers::capture_provider;
    use super::{capture, prepare, repository, StorageReadControl};

    let files = tempfile::tempdir().unwrap();
    let repo = repository(&files.path().join("repository"));
    let db = provider.open(&files.path().join("source"));
    db.sql(
        "CREATE ROLE saved_mapped_role;
            CREATE SERVER original_server FOREIGN DATA WRAPPER memory_fdw;
            CREATE SERVER other_server FOREIGN DATA WRAPPER memory_fdw;
            CREATE USER MAPPING FOR saved_mapped_role SERVER original_server",
        &[],
    )
    .unwrap();
    let (original, mapping) = db
        .durable
        .user_mappings
        .read()
        .iter()
        .map(|(key, mapping)| (*key, mapping.clone()))
        .next()
        .unwrap();
    let stored = db.storage.catalog.as_ref().map(|catalog| {
        let mut rows = catalog
            .metadata_with_prefix("uqa.foreign_user_mapping.v1:")
            .unwrap();
        assert_eq!(rows.len(), 1);
        rows.pop().unwrap()
    });
    let mut retained = original;
    match reference {
        MappingReference::RetiredServer => {
            db.sql(
                "DROP SERVER original_server CASCADE;
                    CREATE SERVER original_server FOREIGN DATA WRAPPER memory_fdw",
                &[],
            )
            .unwrap();
        }
        MappingReference::ConflictingServer => {
            retained.server.object_id = db.durable.foreign_servers.read()["other_server"]
                .metadata
                .object_id;
        }
        MappingReference::MissingMappedRole => {
            retained.role.as_mut().unwrap().object_id = [0x77; 16];
        }
    }
    let root = if let Some(persistent) = db.storage.provider.clone() {
        let (name, text) = stored.unwrap();
        let mut row: serde_json::Value = serde_json::from_str(&text).unwrap();
        row["server"] = serde_json::to_value(retained.server).unwrap();
        row["role"] = serde_json::to_value(retained.role).unwrap();
        drop(db);
        let writer = persistent.open_session().unwrap();
        writer
            .catalog
            .set_metadata(&name, &row.to_string())
            .unwrap();
        drop(writer);
        capture_provider(persistent.as_ref(), &repo)
    } else {
        {
            let mut registry = db.durable.user_mappings.write();
            registry.remove(&original).unwrap();
            registry.insert(retained, mapping.clone()).unwrap();
        }
        capture(&db, &repo, None)
    };
    let target = files.path().join("restored");
    match reference {
        MappingReference::RetiredServer => {
            let control = StorageReadControl::with_limit(32 << 20);
            let mut job = begin_provider(provider, &repo, root, &target, &control);
            prepare(&mut job);
            let db = job.publish().unwrap();
            let base = db
                .sql("SELECT oid, umserver FROM pg_user_mapping", &[])
                .unwrap()
                .rows;
            assert_eq!(base.len(), 1);
            assert_eq!(base[0]["oid"], Value::Int(i64::from(mapping.oid)));
            assert_eq!(
                base[0]["umserver"],
                Value::Int(i64::from(original.server.oid))
            );
            assert!(db
                .sql("SELECT * FROM pg_user_mappings", &[])
                .unwrap()
                .rows
                .is_empty());
            let dependencies = db.sql(
                "SELECT refobjid FROM pg_depend WHERE classid=1418 AND objid=$1 AND refclassid=1417 AND deptype='n'",
                &[uqa_sql::SQLParam::Scalar(Value::Int(i64::from(mapping.oid)))],
            ).unwrap().rows;
            assert_eq!(dependencies.len(), 1);
            assert_eq!(dependencies[0]["refobjid"], base[0]["umserver"]);
            let error = db.sql("DROP ROLE saved_mapped_role", &[]).unwrap_err();
            assert_eq!(error.sqlstate(), Some("XX000"));
            assert_eq!(
                error.to_string(),
                format!(
                    "cache lookup failed for foreign server {}",
                    original.server.oid
                )
            );
            assert_eq!(
                db.sql(
                    "SELECT oid FROM pg_roles WHERE rolname='saved_mapped_role'",
                    &[]
                )
                .unwrap()
                .rows
                .len(),
                1
            );
        }
        MappingReference::ConflictingServer => {
            assert_rejected(provider, &repo, root, &target, "live server incarnation");
        }
        MappingReference::MissingMappedRole => {
            assert_rejected(provider, &repo, root, &target, "missing role incarnation");
        }
    }
}
