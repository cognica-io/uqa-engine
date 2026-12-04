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

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn full_and_incremental_restore_large_object_metadata_and_grantors(#[case] provider: Provider) {
    let implicit = |engine: &Engine| LargeObjectMetadata {
        owner: identity(engine, "lo_owner"),
        acl: None,
    };
    let (before, after) = compare_full_and_incremental_restores(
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
        },
        |engine| {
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
            engine.sql(
            "SELECT oid, lomowner::regrole::text AS owner, lomacl::text AS acl FROM pg_catalog.pg_largeobject_metadata ORDER BY oid", &[],
        ).unwrap().rows
        },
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
