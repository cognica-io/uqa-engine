//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Namespace validation must inspect private and retained records without hydrating index payloads.

use super::*;
use crate::{Catalog, ManagedConnection};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use uqa_storage::{
    catalog::{ForeignTableRow, ViewRow},
    mvcc::VersionedSessionOptions,
    CatalogFacade, RelationIdentity, SequenceOptions, SequenceRow, TableSchema,
};

fn text(value: &str) -> ValueRef<'_> {
    ValueRef::Text(value.as_bytes())
}

#[test]
fn private_native_sequence_provenance_follows_generation_replacement_and_undo() {
    let (connection, catalog) = fixture();
    let mut row = catalog.load_sequence_rows().unwrap().remove(0);
    assert!(!catalog
        .sequence_has_private_changes(&row.relation, row.object_id)
        .unwrap());
    connection.begin_transaction().unwrap();
    connection.savepoint("before_definition").unwrap();
    row.definition_generation = [9; 16];
    catalog.replace_sequence_row(&row).unwrap();
    assert!(catalog
        .sequence_has_private_changes(&row.relation, row.object_id)
        .unwrap());
    connection
        .rollback_to_savepoint("before_definition")
        .unwrap();
    assert!(!catalog
        .sequence_has_private_changes(&row.relation, row.object_id)
        .unwrap());
    catalog
        .rename_sequence_row("app.ids", "app.renamed_ids")
        .unwrap();
    row.relation.name = "renamed_ids".into();
    assert!(catalog
        .sequence_has_private_changes(&row.relation, row.object_id)
        .unwrap());
    connection.rollback_transaction().unwrap();
    assert!(!catalog
        .sequence_has_private_changes(&row.relation, row.object_id)
        .unwrap());
}

fn fixture() -> (ManagedConnection, Catalog) {
    fixture_with_entries(70)
}

/// Two indexes of `app.docs`, a column index and a named one, of `entries` entries each. The last entry of each has a large value.
fn fixture_with_entries(entries: i64) -> (ManagedConnection, Catalog) {
    indexed_fixture(ManagedConnection::open_in_memory().unwrap(), entries)
}

fn indexed_fixture(connection: ManagedConnection, entries: i64) -> (ManagedConnection, Catalog) {
    let catalog = Catalog::open(connection.clone()).unwrap();
    catalog.save_schema("app").unwrap();
    catalog
        .save_table(&TableSchema {
            relation: RelationIdentity::new("app", "docs"),
            security: uqa_storage::RelationSecurityRow::legacy("uqa"),
            object_id: [1; 16],
            storage_generation: [2; 16],
            analyzer_json: "{}".into(),
            fts_fields: Vec::new(),
            vector_fields: Vec::new(),
            columns_json: "[]".into(),
            constraints_json: String::new(),
        })
        .unwrap();
    catalog
        .save_view(&ViewRow {
            relation: RelationIdentity::new("app", "visible"),
            security: uqa_storage::RelationSecurityRow::legacy("uqa"),
            definition_json: "{}".into(),
        })
        .unwrap();
    catalog
        .create_sequence_row(&SequenceRow {
            relation: RelationIdentity::new("app", "ids"),
            security: uqa_storage::SequenceSecurityRow::bootstrap(),
            object_id: [3; 16],
            definition_generation: [4; 16],
            start: 1,
            increment: 1,
            current: 1,
            called: false,
            log_count: 0,
            persistence: "p".into(),
            options: SequenceOptions::default(),
            owner: None,
        })
        .unwrap();
    catalog
        .save_foreign_table(&ForeignTableRow {
            relation: RelationIdentity::new("app", "remote"),
            security: uqa_storage::RelationSecurityRow::legacy("uqa"),
            server_name: "remote".into(),
            columns_json: "[]".into(),
            options_json: "{}".into(),
        })
        .unwrap();
    catalog
        .save_catalog_index(
            &RelationIdentity::new("app", "docs_idx"),
            "btree",
            "app.docs",
            "[\"id\"]",
            "{}",
        )
        .unwrap();
    catalog
        .save_model("unrelated", &"x".repeat(128 * 1024))
        .unwrap();
    connection.with(|raw| {
        raw.execute("WITH RECURSIVE ids(id) AS (VALUES (1) UNION ALL SELECT id + 1 FROM ids WHERE id < ?1) INSERT INTO _documents(table_name, doc_id, body) SELECT 'app.docs', id, '{}' FROM ids", [entries])?;
        for field in [rusqlite::types::Value::Text("id".into()), rusqlite::types::Value::Blob(b"id".to_vec())] {
            raw.execute("INSERT INTO _btree_indexes VALUES ('app.docs', ?1)", [&field])?;
            raw.execute(
                "WITH RECURSIVE ids(id) AS (VALUES (1) UNION ALL SELECT id + 1 FROM ids WHERE id < ?3) INSERT INTO _btree_index_entries SELECT 'app.docs', ?1, id, CASE WHEN id = ?3 THEN ?2 ELSE '{\"type\":\"Int\",\"value\":1}' END FROM ids",
                rusqlite::params![field, serde_json::json!({"type": "Str", "value": "x".repeat(64 * 1024)}).to_string(), entries],
            )?;
        }
        Ok(())
    }).unwrap();
    connection
        .bind_native_records(VersionedSessionOptions::default())
        .unwrap();
    (connection, catalog)
}

#[test]
fn private_catalog_corruption_is_rejected_without_consulting_valid_physical_rows() {
    let (connection, catalog) = fixture();
    catalog.migrate_relation_namespace().unwrap();
    for (fault, expected) in [
        ("schema", "missing schema"),
        ("claim", "definition has no matching catalog relation"),
        ("kind", "definition has no matching catalog relation"),
        ("unknown kind", "relation has an unknown kind"),
        (
            "definition kind",
            "definition kind disagrees with its record family",
        ),
        (
            "duplicate",
            "multiple native definitions claim the same relation name",
        ),
        ("orphan", "relation has no matching definition"),
        ("index target", "index references a missing table"),
        ("column index", "B-tree entry references a missing index"),
        ("named index", "B-tree entry references a missing index"),
    ] {
        connection.begin_transaction().unwrap();
        corrupt(&connection, fault);
        let error = catalog.migrate_relation_namespace().unwrap_err();
        assert!(error.to_string().contains(expected), "{fault}: {error}");
        connection.rollback_transaction().unwrap();
        catalog.migrate_relation_namespace().unwrap();
    }
}

fn corrupt(connection: &ManagedConnection, fault: &str) {
    connection
        .with_native_write(|snapshot, batch| {
            let database = NativeRecordOwner::Database(snapshot.database);
            let table = snapshot.table_owner("app.docs")?.unwrap();
            match fault {
                "schema" => {
                    snapshot.delete_prefix(batch, Family::Schemas, database, &[text("app")])?;
                }
                "claim" => snapshot.delete_prefix(
                    batch,
                    Family::Relations,
                    database,
                    &[text("app"), text("docs")],
                )?,
                "kind" => snapshot.put_row(
                    batch,
                    Family::Relations,
                    database,
                    &[text("app"), text("docs"), text("view")],
                )?,
                "unknown kind" => snapshot.put_row(
                    batch,
                    Family::Relations,
                    database,
                    &[text("app"), text("docs"), text("unknown")],
                )?,
                "definition kind" => {
                    snapshot
                        .read_row(Family::Tables, table, &[], |row| {
                            let mut row = row.to_vec();
                            row[2] = text("view");
                            snapshot.put_row(batch, Family::Tables, table, &row)
                        })?
                        .unwrap();
                }
                "duplicate" => {
                    snapshot
                        .read_row(
                            Family::Views,
                            database,
                            &[text("app"), text("visible")],
                            |row| {
                                let mut row = row.to_vec();
                                row[1] = text("docs");
                                snapshot.put_row(batch, Family::Views, database, &row)
                            },
                        )?
                        .unwrap();
                }
                "orphan" => snapshot.put_row(
                    batch,
                    Family::Relations,
                    database,
                    &[text("app"), text("orphan"), text("table")],
                )?,
                "index target" => {
                    snapshot.delete_prefix(batch, Family::Tables, table, &[])?;
                    snapshot.delete_prefix(
                        batch,
                        Family::Relations,
                        database,
                        &[text("app"), text("docs")],
                    )?;
                }
                "column index" => {
                    snapshot.delete_prefix(batch, Family::BtreeIndexes, table, &[text("id")])?;
                }
                "named index" => snapshot.delete_prefix(
                    batch,
                    Family::BtreeIndexes,
                    table,
                    &[ValueRef::Blob(b"id")],
                )?,
                _ => unreachable!(),
            }
            Ok(())
        })
        .unwrap()
        .unwrap();
}

#[test]
fn validation_holds_its_original_view_after_rollback_and_sibling_changes() {
    let (connection, catalog) = fixture();
    connection.begin_transaction().unwrap();
    connection
        .with_native_write(|snapshot, batch| {
            snapshot.delete_prefix(
                batch,
                Family::Relations,
                NativeRecordOwner::Database(snapshot.database),
                &[text("app"), text("visible")],
            )
        })
        .unwrap()
        .unwrap();
    let invalid = connection.native_snapshot().unwrap().unwrap();
    connection.rollback_transaction().unwrap();
    catalog.migrate_relation_namespace().unwrap();
    assert!(invalid.validate_catalog_namespace().is_err());

    let valid = connection.native_snapshot().unwrap().unwrap();
    let sibling = Catalog::open(connection.new_session()).unwrap();
    sibling
        .drop_view(&RelationIdentity::new("app", "visible"))
        .unwrap();
    valid.validate_catalog_namespace().unwrap();
    sibling.migrate_relation_namespace().unwrap();
    assert_eq!(catalog.load_views().unwrap().len(), 0);
}

#[test]
fn validation_pages_past_deleted_entries_without_loading_large_values() {
    let (connection, _) = fixture();
    connection
        .with_native_write(|snapshot, batch| {
            let owner = snapshot.table_owner("app.docs")?.unwrap();
            for id in 1..=65 {
                snapshot.delete_prefix(
                    batch,
                    Family::BtreeIndexEntries,
                    owner,
                    &[text("id"), ValueRef::Integer(id)],
                )?;
            }
            Ok(())
        })
        .unwrap()
        .unwrap();
    let mut snapshot = std::sync::Arc::try_unwrap(connection.native_snapshot().unwrap().unwrap())
        .ok()
        .unwrap();
    snapshot.control = StorageReadControl::with_limit(32 * 1024);
    snapshot.validate_catalog_namespace().unwrap();
    assert_eq!(snapshot.control.memory().used(), 0);
    snapshot.control = StorageReadControl::with_limit(1);
    assert!(snapshot.validate_catalog_namespace().is_err());
    assert_eq!(snapshot.control.memory().used(), 0);
    snapshot.control = StorageReadControl::with_limit(32 * 1024);
    snapshot.control.cancellation().cancel();
    assert!(snapshot.validate_catalog_namespace().is_err());
    assert_eq!(snapshot.control.memory().used(), 0);
}

fn validation_steps(connection: &ManagedConnection, catalog: &Catalog, limit: usize) -> usize {
    sqlite_steps(connection, limit, || {
        catalog.migrate_relation_namespace().unwrap();
    })
}

fn sqlite_steps(connection: &ManagedConnection, limit: usize, action: impl FnOnce()) -> usize {
    let steps = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&steps);
    connection
        .with_physical(|sqlite| {
            sqlite.progress_handler(
                1,
                Some(move || counter.fetch_add(1, Ordering::Relaxed) >= limit),
            )?;
            Ok(())
        })
        .unwrap();
    action();
    connection
        .with_physical(|sqlite| {
            sqlite.progress_handler(0, None::<fn() -> bool>)?;
            Ok(())
        })
        .unwrap();
    steps.load(Ordering::Relaxed)
}

#[test]
fn truncate_publishes_the_same_work_for_different_heap_and_index_sizes() {
    let work = |entries| {
        let (connection, catalog) = fixture_with_entries(entries);
        let mut schema = catalog.load_tables().unwrap().remove(0);
        let versions = || {
            connection
                .with_physical(|sql| {
                    Ok(
                        sql.query_row("SELECT count(*) FROM _uqa_mvcc_versions", [], |row| {
                            row.get::<_, i64>(0)
                        })?,
                    )
                })
                .unwrap()
        };
        let before = versions();
        schema.storage_generation = [3; 16];
        let steps = sqlite_steps(&connection, usize::MAX, || {
            catalog.save_truncated_table(&schema).unwrap();
        });
        let written = versions() - before;
        assert!(steps > 0 && written > 0);
        let snapshot = connection.native_snapshot().unwrap().unwrap();
        let owner = snapshot.table_owner("app.docs").unwrap().unwrap();
        for family in [Family::Documents, Family::BtreeIndexEntries] {
            snapshot
                .visit_rows(family, Some(owner), &[], |_| panic!("retained {family:?}"))
                .unwrap();
        }
        let mut indexes = 0;
        snapshot
            .visit_rows(Family::BtreeIndexes, Some(owner), &[], |_| {
                indexes += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(indexes, 2);
        (steps, written)
    };
    assert_eq!(work(70), work(7_000));
}

#[test]
fn truncate_keeps_standalone_names_distinct_from_generation_addresses() {
    let (connection, catalog) = fixture();
    let mut replacement = catalog.load_tables().unwrap().remove(0);
    replacement.storage_generation = [9; 16];
    catalog.save_truncated_table(&replacement).unwrap();
    let address: String = connection
        .with_physical(|sql| {
            Ok(sql.query_row(
                "SELECT table_name FROM _btree_indexes WHERE table_name != ?1 LIMIT 1",
                [replacement.relation.qualified_name()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let bind = |name: &str| {
        connection.with_native_write(|snapshot, batch| snapshot.ensure_table_owner(name, batch))
    };
    let error = bind(&address).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("standalone name overlaps a native heap address"),
        "{error}"
    );
    let separate = format!("{}\0日本語", replacement.relation.qualified_name());
    let owner = bind(&separate).unwrap().unwrap();
    connection.reclaim_obsolete().unwrap();
    assert_eq!(
        connection
            .native_snapshot()
            .unwrap()
            .unwrap()
            .table_owner(&separate)
            .unwrap(),
        Some(owner)
    );
}

#[test]
fn truncate_rejects_rebinding_a_retained_heap() {
    let (_connection, catalog) = fixture();
    let original = catalog.load_tables().unwrap().remove(0);
    let mut replacement = original.clone();
    replacement.storage_generation = [9; 16];
    catalog.save_truncated_table(&replacement).unwrap();
    let error = catalog.save_table(&original).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot bind a retired native heap"),
        "{error}"
    );
    assert_eq!(
        catalog.load_tables().unwrap()[0].storage_generation,
        replacement.storage_generation
    );
}

#[test]
fn retirement_metadata_follows_the_heap_at_each_catalog_read_boundary() {
    use uqa_storage::{
        catalog::text_input::{CatalogTextFamily, CatalogTextLimits, CatalogTextStep},
        document_store::identifiers::DocumentIdNamespace,
        mvcc::HeapRetirementKeys,
    };

    let (connection, catalog) = fixture();
    let mut table = catalog.load_tables().unwrap().remove(0);
    let keys = HeapRetirementKeys::for_table(DocumentIdNamespace {
        object: table.object_id,
        generation: table.storage_generation,
    });
    let location = uqa_core::TupleLocation::new(0, 1).unwrap();
    let control = StorageReadControl::with_limit(4 << 20);
    let limits = CatalogTextLimits {
        maximum_key_bytes: control.memory().limit(),
        maximum_value_bytes: control.memory().limit(),
    };
    keys.record(&catalog, location, std::num::NonZeroU32::MIN, None)
        .unwrap();
    let rows = catalog.metadata_with_prefix(keys.prefix()).unwrap();
    assert_eq!(rows.len(), 1);
    let (key, value) = &rows[0];
    let check = |visible: bool| {
        assert_eq!(
            catalog.get_metadata(key).unwrap().as_ref(),
            visible.then_some(value)
        );
        assert_eq!(
            keys.read(&catalog, location, None, &control)
                .unwrap()
                .is_some(),
            visible
        );
        assert_eq!(
            catalog
                .metadata_with_prefix(keys.prefix())
                .unwrap()
                .as_slice(),
            if visible { rows.as_slice() } else { &[] }
        );
        let found = catalog
            .heap_retirement_locations(&keys, &control)
            .unwrap()
            .collect::<uqa_storage::StorageBackendResult<Vec<_>>>()
            .unwrap();
        assert_eq!(found, visible.then_some(location).as_slice());
        let mut input = catalog
            .begin_text_input(CatalogTextFamily::Metadata, limits, &control)
            .unwrap();
        let mut hits = 0;
        loop {
            match input.advance().unwrap() {
                CatalogTextStep::Pending => (),
                CatalogTextStep::Row(row) => hits += usize::from(row.name == *key),
                CatalogTextStep::Complete => break,
            }
        }
        assert_eq!(hits, usize::from(visible));
    };
    check(true);
    table.storage_generation = [9; 16];
    connection.begin_transaction().unwrap();
    catalog.save_truncated_table(&table).unwrap();
    check(false);
    let hidden = catalog.heap_retirement_locations(&keys, &control).unwrap();
    connection.rollback_transaction().unwrap();
    check(true);
    assert_eq!(hidden.count(), 0);
    let mut retained = catalog.heap_retirement_locations(&keys, &control).unwrap();
    catalog.save_truncated_table(&table).unwrap();
    check(false);
    assert_eq!(retained.next().unwrap().unwrap(), location);
    assert!(retained.next().is_none());
}

#[test]
fn truncate_keeps_a_committed_reader_and_vacuum_collects_only_after_its_release() {
    use uqa_storage::mvcc::{MultiXactStatus, TupleVersionMark, TupleXmax};
    let (connection, catalog) = fixture();
    let location = uqa_core::TupleLocation::new(0, 1).unwrap().to_le_bytes();
    let mark = TupleVersionMark {
        xmax: TupleXmax::single(
            std::num::NonZeroU32::new(501).unwrap(),
            MultiXactStatus::ForShare,
        ),
        retiring_command: None,
    };
    connection
        .with_native_write(|snapshot, batch| {
            let owner = snapshot.table_owner("app.docs")?.unwrap();
            let NativeRecordOwner::Object {
                identity,
                generation,
            } = owner
            else {
                unreachable!()
            };
            let payload = mark.encode(&snapshot.control)?;
            snapshot.put_row(
                batch,
                Family::TupleMarks,
                owner,
                &[
                    ValueRef::Blob(&identity),
                    ValueRef::Blob(&generation),
                    ValueRef::Blob(&location),
                    ValueRef::Blob(&payload),
                ],
            )
        })
        .unwrap()
        .unwrap();
    let reader = connection.native_snapshot().unwrap().unwrap();
    let original = reader.table_owner("app.docs").unwrap().unwrap();
    let mut schema = catalog.load_tables().unwrap().remove(0);
    schema.storage_generation = [9; 16];
    catalog.save_truncated_table(&schema).unwrap();
    let revisions = catalog.cache_revisions().unwrap();
    connection.reclaim_obsolete().unwrap();
    assert!(reader
        .contains_row(Family::Documents, original, &[ValueRef::Integer(1)])
        .unwrap());
    assert!(reader
        .contains_row(
            Family::BtreeIndexEntries,
            original,
            &[text("id"), ValueRef::Integer(1)]
        )
        .unwrap());
    assert!(reader
        .contains_row(Family::TupleMarks, original, &[ValueRef::Blob(&location)])
        .unwrap());
    let physical_rows = || {
        connection
            .with_physical(|sql| {
                Ok(sql.query_row(
            "SELECT (SELECT count(*) FROM _documents), (SELECT count(*) FROM _btree_index_entries),
             (SELECT count(*) FROM _uqa_mvcc_native_tuple_marks)",
            [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)),
        )?)
            })
            .unwrap()
    };
    assert_eq!(physical_rows(), (70, 140, 1));
    drop(reader);
    connection.reclaim_obsolete().unwrap();
    assert_eq!(physical_rows(), (0, 0, 0));
    assert_eq!(revisions, catalog.cache_revisions().unwrap());
    let reader = connection.native_snapshot().unwrap().unwrap();
    assert!(!reader
        .contains_row(Family::TupleMarks, original, &[ValueRef::Blob(&location)])
        .unwrap());
    assert!(!reader
        .contains_row(Family::Documents, original, &[ValueRef::Integer(1)])
        .unwrap());
    assert!(!reader
        .contains_row(
            Family::BtreeIndexEntries,
            original,
            &[text("id"), ValueRef::Integer(1)]
        )
        .unwrap());
}

#[test]
fn validation_reads_one_entry_of_an_index_that_exists() {
    let work = |entries| {
        let (connection, catalog) = fixture_with_entries(entries);
        validation_steps(&connection, &catalog, usize::MAX)
    };
    let few = work(70);
    assert_ne!(few, 0, "the validation ran on the observed connection");
    assert_eq!(
        work(7_000),
        few,
        "an index is validated by one of its entries, however many it has"
    );
}

#[test]
fn validation_reads_every_entry_of_an_index_that_does_not_exist() {
    let (connection, catalog) = fixture();
    let change = |change: &dyn Fn(
        &NativeSnapshot,
        &mut dyn uqa_storage::KeyValueBatch,
        NativeRecordOwner,
    ) -> Result<()>| {
        connection
            .with_native_write(|snapshot, batch| {
                let table = snapshot.table_owner("app.docs")?.unwrap();
                change(snapshot, batch, table)
            })
            .unwrap()
            .unwrap();
    };
    connection.begin_transaction().unwrap();
    // The column index is dropped, and more of its first entries than one page holds with it.
    change(&|snapshot, batch, table| {
        snapshot.delete_prefix(batch, Family::BtreeIndexes, table, &[text("id")])?;
        for id in (1..=65).chain([70]) {
            snapshot.delete_prefix(
                batch,
                Family::BtreeIndexEntries,
                table,
                &[text("id"), ValueRef::Integer(id)],
            )?;
        }
        Ok(())
    });
    let error = catalog.migrate_relation_namespace().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("B-tree entry references a missing index"),
        "an entry after the deleted ones is live: {error}"
    );
    // With every entry of the dropped index deleted, the entries of the named index that follow still have theirs.
    change(&|snapshot, batch, table| {
        snapshot.delete_prefix(batch, Family::BtreeIndexEntries, table, &[text("id")])
    });
    catalog.migrate_relation_namespace().unwrap();
    change(&|snapshot, batch, table| {
        snapshot.delete_prefix(batch, Family::BtreeIndexes, table, &[ValueRef::Blob(b"id")])
    });
    let error = catalog.migrate_relation_namespace().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("B-tree entry references a missing index"),
        "the index after a dropped one is validated: {error}"
    );
    connection.rollback_transaction().unwrap();
    catalog.migrate_relation_namespace().unwrap();
}

#[test]
fn a_million_compacted_deletions_do_not_add_work_to_namespace_validation() {
    let reopened_work = |deleted: i64, limit| {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("catalog.db");
        {
            let (connection, _catalog) =
                indexed_fixture(ManagedConnection::open(&path).unwrap(), 70);
            let snapshot = connection.native_snapshot().unwrap().unwrap();
            let owner = snapshot.table_owner("app.docs").unwrap().unwrap();
            let identity = NativeRecordIdentity::new(Family::BtreeIndexEntries, owner).unwrap();
            let key = |id| {
                identity
                    .encode_key(&[text("dropped"), ValueRef::Integer(id)], &snapshot.control)
                    .unwrap()
            };
            let sequence = snapshot.view.sequence().as_u64().to_be_bytes();
            // VACUUM stores contiguous deleted records in runs, including a short final run.
            connection.with_physical(|sqlite| {
                let _permit = crate::mvcc::WritePermit::for_native_restore(sqlite)?;
                let transaction = sqlite.unchecked_transaction()?;
                {
                    let mut insert = transaction.prepare(
                        "INSERT INTO _uqa_mvcc_runs(key_length, first_key, last_key, sequence, kind, value)
                         VALUES(length(?1), ?1, ?2, ?3, 0, NULL)",
                    )?;
                    for first in (1..=deleted).step_by(128) {
                        insert.execute(rusqlite::params![&*key(first), &*key((first + 127).min(deleted)), sequence.as_slice()])?;
                    }
                }
                transaction.commit()?;
                Ok(())
            }).unwrap();
            for id in [1, deleted / 2, deleted] {
                assert!(
                    !snapshot
                        .view
                        .metadata(&key(id), &snapshot.control)
                        .unwrap()
                        .unwrap()
                        .live
                );
            }
        }
        let connection = ManagedConnection::open(&path).unwrap();
        connection
            .bind_native_records(VersionedSessionOptions::default())
            .unwrap();
        let catalog = Catalog::open(connection.clone()).unwrap();
        validation_steps(&connection, &catalog, limit)
    };
    let small = reopened_work(128, usize::MAX);
    assert_ne!(small, 0);
    assert!(reopened_work(1_000_000, small) <= small);
}
