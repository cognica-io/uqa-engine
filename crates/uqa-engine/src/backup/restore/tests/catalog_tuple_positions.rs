//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::{tests::providers::Provider, Engine};
use uqa_core::{catalog_acl::RelationTupleLocations, RelationIdentity};
use uqa_storage::catalog::relation_acl::RelationAclTuple;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn view_and_foreign_table_grants_restore_the_same_row_versions(#[case] provider: Provider) {
    let view = RelationIdentity::new("public", "saved_view");
    let foreign = RelationIdentity::new("public", "remote_values");
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "CREATE ROLE viewer; CREATE TABLE vals(v integer);
                CREATE VIEW saved_view AS SELECT v FROM vals;
                CREATE SERVER source FOREIGN DATA WRAPPER memory_fdw;
                CREATE FOREIGN TABLE remote_values(v integer) SERVER source",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "GRANT SELECT(v) ON saved_view TO viewer;
                GRANT SELECT ON remote_values TO viewer",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            let snapshot = engine.catalog_read_view();
            let catalog = &snapshot.snapshot().definitions;
            let view = catalog.views[&view].security.tuple_locations.clone();
            let foreign = catalog.foreign_table_security[&foreign]
                .tuple_locations
                .clone();
            assert_ne!(view.relation.unwrap(), foreign.relation.unwrap());
            assert_ne!(view.columns["v"], foreign.columns["v"]);
            (view, foreign)
        },
    );
    assert_eq!(before.0.relation, after.0.relation);
    assert_ne!(before.0.columns["v"], after.0.columns["v"]);
    assert_ne!(before.1.relation, after.1.relation);
    assert_eq!(before.1.columns["v"], after.1.columns["v"]);
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn predecessor_acl_upgrade_retains_its_revision_and_adjacent_positions(#[case] provider: Provider) {
    let files = tempfile::tempdir().unwrap();
    let path = files.path().join("database");
    let source = provider.open(&path);
    source
        .sql(
            "CREATE ROLE viewer; CREATE TABLE vals(v integer, unchanged integer);
        GRANT SELECT(v) ON vals TO viewer",
            &[],
        )
        .unwrap();
    let name = RelationIdentity::new("public", "vals");
    let view = source.catalog_read_view();
    let before = &view.snapshot().tables[&name].security;
    let previous = RelationAclTuple::new(Some(before.column_acls["v"].clone())).unwrap();
    let existing = before.tuple_locations.clone();
    drop(view);
    source.sql("BEGIN", &[]).unwrap();
    source.prepare_explicit_transaction_writer().unwrap();
    let catalog = source.storage.catalog.as_ref().unwrap();
    catalog
        .save_relation_acl(&name, Some("v"), &previous)
        .unwrap();
    catalog
        .delete_metadata("uqa.catalog.relation_tuple_locations")
        .unwrap();
    source.sql("COMMIT", &[]).unwrap();
    drop(source);

    let positions = |engine: &Engine| -> RelationTupleLocations {
        let snapshot = engine.catalog_read_view();
        let security = &snapshot.snapshot().tables[&name].security;
        assert_eq!(
            security.acl_revisions.get(Some("v")),
            Some(previous.revision)
        );
        assert_eq!(
            security.column_acls["v"].as_slice(),
            previous.acl.as_deref().unwrap()
        );
        security.tuple_locations.clone()
    };
    let reopened = provider.open(&path);
    let placed = positions(&reopened);
    assert_eq!(placed.relation, existing.relation);
    assert_eq!(placed.columns["unchanged"], existing.columns["unchanged"]);
    assert_ne!(placed.columns["v"], existing.columns["v"]);
    drop(reopened);
    assert_eq!(positions(&provider.open(&path)), placed);
}
