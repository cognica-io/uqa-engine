//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::{tests::providers::Provider, Engine};
use uqa_core::{catalog_acl::RelationTupleLocations, RelationIdentity};
use uqa_storage::catalog::relation_acl::RelationAclTuple;

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn open_places_dropped_attributes_without_changing_access_control(#[case] provider: Provider) {
    let files = tempfile::tempdir().unwrap();
    let path = files.path().join("database");
    let source = provider.open(&path);
    source
        .sql(
            "CREATE ROLE viewer; CREATE TABLE vals(v integer, unchanged integer, retired integer);
        ALTER TABLE vals DROP COLUMN retired;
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
    let mut definition = catalog
        .load_tables()
        .unwrap()
        .into_iter()
        .find(|table| table.relation == name)
        .unwrap();
    let uqa_storage::RelationSecurityRow::Bound(authority) = &mut definition.security else {
        panic!("expected bound table privileges");
    };
    let dropped = uqa_sql::catalog::composite_type::StoredCompositeAttribute::dropped_name(3);
    assert!(authority.tuple_locations.columns.remove(&dropped).is_some());
    catalog.save_table(&definition).unwrap();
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
        assert!(security.tuple_locations.columns.contains_key(&dropped));
        assert!(!security.column_acls.contains_key(&dropped));
        assert!(!security.acl_revisions.columns.contains_key(&dropped));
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
