//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A relation lock retains its catalog OID across private namespace and relation changes.

use super::{Engine, Provider};
use uqa_core::Value;

fn relation_oid(owner: &Engine, name: &str) -> i64 {
    let rows = owner
        .sql(
            &format!("SELECT '{name}'::regclass::oid::bigint AS oid"),
            &[],
        )
        .unwrap()
        .rows;
    let Value::Int(oid) = rows[0]["oid"] else {
        panic!("invalid relation OID in {rows:?}")
    };
    oid
}

fn held(observer: &Engine, pid: i32, oid: i64) -> Vec<(Value, Value)> {
    let sql = format!(
        "SELECT mode, fastpath FROM pg_locks
         WHERE pid={pid} AND locktype='relation' AND relation::oid::bigint={oid} AND granted
         ORDER BY mode"
    );
    observer
        .sql(&sql, &[])
        .unwrap()
        .rows
        .into_iter()
        .map(|row| (row["mode"].clone(), row["fastpath"].clone()))
        .collect()
}

fn shared_table_modes(modes: &[&str]) -> Vec<(Value, Value)> {
    modes
        .iter()
        .map(|mode| (Value::Str((*mode).into()), Value::Bool(false)))
        .collect()
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn sql_fast_path_capacity_is_shared_by_modes_in_each_oid_group(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let owner = provider.open(&directory.path().join("slot_groups.db"));
    let definitions = (0..72)
        .map(|i| format!("CREATE TABLE slot{i}(v int)"))
        .collect::<Vec<_>>()
        .join(";");
    owner.sql(&definitions, &[]).unwrap();
    let catalog = owner
        .sql(
            "SELECT relname, oid::bigint AS oid FROM pg_class
             WHERE relnamespace='public'::regnamespace AND relname LIKE 'slot%'
             ORDER BY oid::bigint",
            &[],
        )
        .unwrap();
    let mut groups = [const { Vec::new() }; 4];
    for row in catalog.rows {
        let (Value::Str(name), Value::Int(oid)) = (&row["relname"], &row["oid"]) else {
            panic!("invalid relation address")
        };
        groups[usize::try_from(*oid).unwrap() & 3].push((name.clone(), *oid));
    }
    let group = groups
        .iter()
        .find(|group| group.len() >= 18)
        .expect("18 OIDs in one group");
    let names = group[..18]
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(",");
    owner
        .sql(
            &format!(
                "BEGIN; LOCK {names} IN ACCESS SHARE MODE; LOCK {} IN ROW SHARE MODE",
                group[0].0
            ),
            &[],
        )
        .unwrap();
    let pid = owner.backend_process_id();
    for (index, (_, oid)) in group[..18].iter().enumerate() {
        let mut expected = vec![(
            Value::Str("AccessShareLock".into()),
            Value::Bool(index < 16),
        )];
        if index == 0 {
            expected.push((Value::Str("RowShareLock".into()), Value::Bool(false)));
        }
        assert_eq!(held(&owner, pid, *oid), expected, "group slot {index}");
    }
    owner.sql("ROLLBACK", &[]).unwrap();
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn renamed_and_recreated_relations_keep_their_own_lock_tags(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let observer = provider.open(&directory.path().join("relation_tags.db"));
    let owner = observer.new_session().unwrap();
    observer.sql("CREATE TABLE rename_me(i int)", &[]).unwrap();
    let original = relation_oid(&observer, "rename_me");
    owner.sql("BEGIN; ALTER TABLE rename_me RENAME TO new_name; CREATE TABLE rename_me(i int); LOCK TABLE rename_me IN ACCESS SHARE MODE", &[]).unwrap();
    let replacement = relation_oid(&owner, "rename_me");
    assert_ne!(original, replacement);
    assert_eq!(relation_oid(&owner, "new_name"), original);
    assert_eq!(relation_oid(&observer, "rename_me"), original);
    let pid = owner.backend_process_id();
    assert_eq!(
        held(&observer, pid, original),
        shared_table_modes(&["AccessExclusiveLock"])
    );
    assert_eq!(
        held(&observer, pid, replacement),
        shared_table_modes(&["AccessExclusiveLock", "AccessShareLock"])
    );
    owner.sql("ROLLBACK", &[]).unwrap();
    assert!(held(&observer, pid, original).is_empty());
    assert!(held(&observer, pid, replacement).is_empty());
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn a_private_temporary_relation_reports_its_owning_oid(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let observer = provider.open(&directory.path().join("private_lock.db"));
    let owner = observer.new_session().unwrap();
    owner
        .sql(
            "BEGIN; CREATE TEMP TABLE hidden(i int); LOCK TABLE hidden IN SHARE MODE",
            &[],
        )
        .unwrap();
    let hidden = relation_oid(&owner, "hidden");
    let visible = observer
        .sql("SELECT to_regclass('hidden') IS NULL AS private", &[])
        .unwrap();
    assert_eq!(visible.rows[0]["private"], Value::Bool(true));
    assert_eq!(
        held(&observer, owner.backend_process_id(), hidden),
        shared_table_modes(&["AccessExclusiveLock", "ShareLock"])
    );
    owner.sql("ROLLBACK", &[]).unwrap();
    assert!(held(&observer, owner.backend_process_id(), hidden).is_empty());
}
