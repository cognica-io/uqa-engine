//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Foreign-key actions use the table generation selected after catalog refresh.

use super::catalog_capture::pause_automatic_statistics;
use crate::tests::providers::Provider;
use uqa_core::RelationIdentity;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn incoming_keys_follow_definition_changes_and_keep_retained_readers(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("incoming"));
    pause_automatic_statistics(&db);
    db.sql(r#"
        CREATE SCHEMA selected;
        CREATE TABLE public."p.q" (id integer PRIMARY KEY);
        CREATE TABLE selected."p.q" (id integer PRIMARY KEY);
        CREATE TABLE child (a integer CONSTRAINT inline_key REFERENCES selected."p.q"(id),
                            b integer, CONSTRAINT table_key FOREIGN KEY(b) REFERENCES selected."p.q"(id));
        SET search_path TO selected, public"#, &[]).unwrap();
    let target = RelationIdentity::new("selected", "p.q");
    let retained = db.restored_catalog_read_view();
    let keys = retained.foreign_key_referrers(&target).unwrap();
    assert_eq!(keys.len(), 2);
    assert!(keys
        .iter()
        .all(|(source, key)| source == "public.child" && key.ref_table == target.qualified_name()));
    assert!(db.try_referrers_to(r#"public."p.q""#).unwrap().is_empty());
    let selected = || db.try_referrers_to(r#""p.q""#).unwrap();
    assert_eq!(selected(), keys);
    db.sql(
        "BEGIN; SAVEPOINT original; ALTER TABLE child ALTER CONSTRAINT table_key NOT ENFORCED",
        &[],
    )
    .unwrap();
    let current = selected();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].1.name.as_deref(), Some("inline_key"));
    db.sql("ALTER TABLE child DROP CONSTRAINT inline_key", &[])
        .unwrap();
    assert!(selected().is_empty());
    db.sql("ROLLBACK TO original", &[]).unwrap();
    assert_eq!(selected(), keys);
    db.sql("COMMIT", &[]).unwrap();
    if db.is_persistent() {
        let peer = db.new_session().unwrap();
        pause_automatic_statistics(&peer);
        peer.sql("ALTER TABLE public.child RENAME TO renamed", &[])
            .unwrap();
    } else {
        db.sql("ALTER TABLE public.child RENAME TO renamed", &[])
            .unwrap();
    }
    let renamed = selected();
    assert_eq!(renamed.len(), keys.len());
    assert!(renamed.iter().all(|(source, _)| source == "public.renamed"));
    assert!(std::ptr::eq(
        keys,
        retained.foreign_key_referrers(&target).unwrap()
    ));
}

#[test]
fn referrer_lookup_allocations_do_not_depend_on_unrelated_relations() {
    let directory = tempfile::tempdir().unwrap();
    let db = Provider::Memory.open(&directory.path().join("incoming"));
    db.sql("CREATE TABLE parent(id int PRIMARY KEY); CREATE TABLE child(pid int REFERENCES parent(id))", &[]).unwrap();
    let lookup = || {
        let refs = db.referrers_in_execution("parent").unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].0, "public.child");
    };
    let work = |extra| {
        for i in 0..extra {
            db.sql(
                &format!("CREATE TABLE unrelated_{i}(id int PRIMARY KEY)"),
                &[],
            )
            .unwrap();
        }
        lookup();
        allocation_counter::measure(lookup)
    };
    let before = work(0);
    let after = work(32);
    assert_eq!(after.count_total, before.count_total);
    assert_eq!(after.bytes_total, before.bytes_total);
}
