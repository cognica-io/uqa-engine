//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::{tests::providers::Provider, Engine};
use uqa_core::{
    catalog_role::{BoundAclEntry, RoleIdentity},
    Value,
};
use uqa_sql::catalog::security::large_objects::{LargeObjectMetadata, LargeObjectPrivileges};
use uqa_storage::{
    large_object::{truncate, write, LargeObjectError},
    read_control::StorageReadControl,
    DocumentStore,
};

fn write_metadata(engine: &Engine, rows: &[(u32, Option<LargeObjectMetadata>)]) {
    engine
        .with_implicit_definition_transaction(|engine| {
            let mut objects = engine.durable.large_objects.write();
            for (oid, metadata) in rows {
                if let Some(catalog) = engine.storage.catalog.as_deref() {
                    uqa_execution::catalog::large_objects::persist(
                        catalog,
                        *oid,
                        metadata.as_ref(),
                    )?;
                }
                match metadata {
                    Some(value) => objects.insert(*oid, value.clone())?,
                    None => {
                        assert!(objects.remove(oid)?);
                    }
                }
            }
            drop(objects);
            engine.note_catalog_registry_changed();
            Ok(())
        })
        .unwrap();
}

fn identity(engine: &Engine, name: &str) -> RoleIdentity {
    engine.durable.roles.read().get(name).unwrap().identity()
}

fn reader_acl(engine: &Engine, grant_option: bool) -> LargeObjectMetadata {
    let owner = identity(engine, "lo_owner");
    LargeObjectMetadata {
        owner,
        acl: Some(vec![BoundAclEntry {
            role: Some(identity(engine, "lo_reader")),
            grantor: owner,
            privileges: LargeObjectPrivileges {
                select: true,
                update: grant_option,
            },
            grant_options: LargeObjectPrivileges {
                select: false,
                update: grant_option,
            },
        }]),
    }
}

fn edit_pages(
    engine: &Engine,
    oid: u32,
    operation: impl FnOnce(&mut dyn DocumentStore, &StorageReadControl) -> Result<(), LargeObjectError>,
) {
    engine
        .with_implicit_definition_transaction(|engine| {
            let control = engine.query_retention_control()?;
            if let Some(backend) = engine.storage.backend.as_ref() {
                let mut store = backend
                    .document_store(&uqa_execution::catalog::large_objects::page_store_name(oid));
                operation(store.as_mut(), &control)
            } else {
                engine
                    .durable
                    .large_object_pages
                    .write()
                    .edit(oid, |store| operation(store, &control))
            }
            .unwrap();
            Ok(())
        })
        .unwrap();
}

fn page_values(engine: &Engine) -> Vec<(Value, Value, Value)> {
    engine
        .sql(
            "SELECT loid, pageno, data FROM pg_catalog.pg_largeobject ORDER BY loid, pageno",
            &[],
        )
        .unwrap()
        .rows
        .into_iter()
        .map(|row| {
            (
                row["loid"].clone(),
                row["pageno"].clone(),
                row["data"].clone(),
            )
        })
        .collect()
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn page_catalog_privileges_and_cursor_snapshot(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("source"));
    engine
        .sql("CREATE ROLE lo_owner; CREATE ROLE lo_reader", &[])
        .unwrap();
    let object = LargeObjectMetadata {
        owner: identity(&engine, "lo_owner"),
        acl: None,
    };
    write_metadata(&engine, &[(73, Some(object))]);
    edit_pages(&engine, 73, |store, control| {
        write(store, 0, &[0x7f], control)
    });
    for role in ["lo_owner", "lo_reader"] {
        engine
            .sql(&format!("BEGIN; SET LOCAL ROLE {role}"), &[])
            .unwrap();
        let rows = engine
            .sql("SELECT oid FROM pg_largeobject_metadata WHERE oid=73", &[])
            .unwrap()
            .rows;
        assert_eq!(rows[0]["oid"], Value::Int(73));
        let error = engine
            .sql("SELECT data FROM pg_largeobject", &[])
            .unwrap_err();
        assert_eq!(error.sqlstate(), Some("42501"), "{error}");
        engine.sql("ROLLBACK", &[]).unwrap();
    }
    engine.sql("GRANT SELECT ON pg_catalog.pg_largeobject TO lo_reader; BEGIN; SET LOCAL ROLE lo_reader", &[]).unwrap();
    assert_eq!(
        page_values(&engine),
        [(Value::Int(73), Value::Int(0), Value::Bytes(vec![0x7f]))]
    );
    engine.sql("ROLLBACK; BEGIN; DECLARE saved_pages NO SCROLL CURSOR FOR SELECT pageno,data FROM pg_largeobject WHERE loid=73 ORDER BY pageno", &[]).unwrap();
    edit_pages(&engine, 73, |store, control| {
        write(store, 0, &[0x80], control)?;
        write(store, 4096, &[0xff], control)
    });
    assert_eq!(page_values(&engine).len(), 2);
    let retained = engine.sql("FETCH ALL FROM saved_pages", &[]).unwrap().rows;
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0]["pageno"], Value::Int(0));
    assert_eq!(retained[0]["data"], Value::Bytes(vec![0x7f]));
    engine.sql("ROLLBACK", &[]).unwrap();
    assert_eq!(
        page_values(&engine),
        [(Value::Int(73), Value::Int(0), Value::Bytes(vec![0x7f]))]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn full_and_incremental_restore_large_object_catalogs(#[case] provider: Provider) {
    let implicit = |engine: &Engine| LargeObjectMetadata {
        owner: identity(engine, "lo_owner"),
        acl: None,
    };
    let ((before, initial_pages), (after, changed_pages)) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql("CREATE ROLE lo_owner; CREATE ROLE lo_reader", &[])
                .unwrap();
            write_metadata(
                engine,
                &[
                    (1, Some(implicit(engine))),
                    (2, Some(reader_acl(engine, false))),
                    (3, Some(implicit(engine))),
                ],
            );
            edit_pages(engine, 1, |store, control| {
                write(store, 0, &[0xff], control)
            });
            edit_pages(engine, 2, |store, control| {
                write(store, 0, &[0, 0x80], control)?;
                write(store, 8193, &[0xaa], control)
            });
            edit_pages(engine, 3, |store, control| {
                write(store, 4096, &[0xfc], control)
            });
        },
        |engine| {
            edit_pages(engine, 1, |store, _control| Ok(store.clear()?));
            edit_pages(engine, 2, |store, control| {
                truncate(store, 2048, control)?;
                write(store, 4099, &[0xbb], control)
            });
            write_metadata(
                engine,
                &[
                    (1, None),
                    (2, Some(reader_acl(engine, true))),
                    (
                        4,
                        Some(LargeObjectMetadata {
                            acl: Some(vec![]),
                            ..implicit(engine)
                        }),
                    ),
                ],
            );
        },
        |engine| {
            let metadata = engine.sql(
            "SELECT oid, lomowner::regrole::text AS owner, lomacl::text AS acl FROM pg_catalog.pg_largeobject_metadata ORDER BY oid", &[],
        ).unwrap().rows;
            (metadata, page_values(engine))
        },
    );
    let page = |oid, number, bytes: &[u8]| {
        (
            Value::Int(oid),
            Value::Int(number),
            Value::Bytes(bytes.to_vec()),
        )
    };
    assert_eq!(
        initial_pages,
        [
            page(1, 0, &[0xff]),
            page(2, 0, &[0, 0x80]),
            page(2, 4, &[0, 0xaa]),
            page(3, 2, &[0xfc])
        ]
    );
    assert_eq!(
        changed_pages,
        [
            page(2, 0, &[0, 0x80]),
            page(2, 1, &[]),
            page(2, 2, &[0, 0, 0, 0xbb]),
            page(3, 2, &[0xfc])
        ]
    );
    assert_eq!(before.len(), 3);
    assert_eq!(after.len(), 3);
    assert_eq!(before[0]["oid"], Value::Int(1));
    assert_eq!(before[0]["acl"], Value::Null);
    assert_eq!(
        before[1]["acl"],
        Value::Str("{lo_reader=r/lo_owner}".into())
    );
    assert_eq!(before[2], after[1]);
    assert_eq!(after[0]["oid"], Value::Int(2));
    assert_eq!(
        after[0]["acl"],
        Value::Str("{lo_reader=rw*/lo_owner}".into())
    );
    assert_eq!(after[2]["oid"], Value::Int(4));
    assert_eq!(after[2]["acl"], Value::Str("{}".into()));
    assert!(before
        .iter()
        .chain(&after)
        .all(|row| row["owner"] == Value::Str("lo_owner".into())));
}
