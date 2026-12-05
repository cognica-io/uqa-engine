//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::catalog_role::RoleIdentity;

#[test]
fn tuple_replacements_distinguish_equal_acl_values_and_preserve_siblings() {
    let mut security = BoundRelationSecurity::owner(RoleIdentity::BOOTSTRAP);
    let acl = vec![BoundACLEntry {
        role: None,
        grantor: security.role_owner,
        privileges: TablePrivileges::ALL,
        grant_options: TablePrivileges::default(),
    }];
    let first = RelationACLTuple::new(Some(acl.clone())).unwrap();
    let equal = RelationACLTuple::new(Some(acl)).unwrap();
    assert_ne!(first.revision, equal.revision);
    first.apply(Some("a"), &mut security).unwrap();
    equal.apply(Some("b"), &mut security).unwrap();
    let cleared = RelationACLTuple::new(Some(Vec::new())).unwrap();
    cleared.apply(Some("a"), &mut security).unwrap();
    assert!(!security.column_acls.contains_key("a"));
    assert!(security.column_acls.contains_key("b"));
    assert_eq!(
        security.acl_revisions.get(Some("a")),
        Some(cleared.revision)
    );
    assert_eq!(security.acl_revisions.get(Some("b")), Some(equal.revision));
    assert_eq!(security.acl, None);
}

#[test]
fn names_and_tuple_kinds_have_unambiguous_keys() {
    let relation = RelationIdentity::new("a:b\0", "c\"d");
    let other = RelationIdentity::new("a", "b\0:c\"d");
    for column_name in [None, Some(""), Some("null"), Some("a:b\0\"%")] {
        let encoded = key(&relation, column_name);
        assert_eq!(
            column(&prefix(&relation), &encoded).unwrap().as_deref(),
            column_name
        );
        assert!(!encoded.starts_with(&prefix(&other)));
    }
    assert_ne!(key(&relation, None), key(&relation, Some("null")));
}

#[test]
fn placing_a_dropped_attribute_records_only_its_address() {
    let read = crate::read_control::StorageReadControl::with_limit(32 << 10);
    let name = "........pg.dropped.3........";
    let address = uqa_core::TupleLocation::new(4, 9).unwrap();
    let mut security = BoundRelationSecurity::owner(RoleIdentity::BOOTSTRAP);
    let bytes = b"UQARP01:[4,9]";
    for record in [
        StoredRelationTuple::decode(bytes).unwrap(),
        StoredRelationTuple::decode_with_control(bytes, &read)
            .unwrap()
            .into_parts()
            .0,
        StoredRelationTuple::place_existing(None, None, address, &read)
            .unwrap()
            .into_parts()
            .0,
    ] {
        record.apply(Some(name), &mut security).unwrap();
        assert_eq!(security.tuple_locations.get(Some(name)), Some(address));
        assert!(security.acl_revisions.is_empty());
        assert!(security.column_acls.is_empty());
    }
    for invalid in [
        b"UQARP01:[0,1]".as_slice(),
        b"UQARP01:[1,0]",
        b"UQARP01:[4294967295,1]",
        b"UQARP01:[              1,1]",
    ] {
        assert!(StoredRelationTuple::decode(invalid).is_err());
        assert!(StoredRelationTuple::decode_with_control(invalid, &read).is_err());
    }
    assert_eq!(read.memory().used(), 0);
}

#[test]
fn corrupt_tuple_versions_and_null_attribute_acls_are_rejected() {
    let tuple = RelationACLTuple::new(None).unwrap();
    let encoded = serde_json::to_value(&tuple).unwrap();
    for field in ["format", "revision", "acl"] {
        let mut missing = encoded.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(RelationACLTuple::decode(&serde_json::to_vec(&missing).unwrap()).is_err());
    }
    let mut zero = tuple.clone();
    zero.revision = [0; 16];
    assert!(RelationACLTuple::decode(&serde_json::to_vec(&zero).unwrap()).is_err());
    let mut security = BoundRelationSecurity::owner(RoleIdentity::BOOTSTRAP);
    assert!(tuple.apply(Some("a"), &mut security).is_err());
    tuple.apply(None, &mut security).unwrap();
}

#[test]
fn replacing_one_catalog_acl_changes_only_its_stored_row_address() {
    let address = |offset| uqa_core::TupleLocation::new(3, offset).unwrap();
    let mut security = BoundRelationSecurity::owner(RoleIdentity::BOOTSTRAP);
    security.tuple_locations.relation = Some(address(1));
    security
        .tuple_locations
        .columns
        .insert("a".into(), address(2));
    security
        .tuple_locations
        .columns
        .insert("b".into(), address(3));
    for (column, replacement) in [(Some("a"), address(4)), (None, address(5))] {
        let entry = RelationACLTuple::new_at(Some(Vec::new()), replacement).unwrap();
        let bytes = serde_json::to_vec(&entry).unwrap();
        let read = crate::read_control::StorageReadControl::with_limit(65536);
        let controlled = RelationACLTuple::decode_with_control(&bytes, &read).unwrap();
        assert_eq!(RelationACLTuple::decode(&bytes).unwrap(), *controlled);
        controlled.apply(column, &mut security).unwrap();
        assert_eq!(security.tuple_locations.get(column), Some(replacement));
        assert_eq!(security.tuple_locations.get(Some("b")), Some(address(3)));
        drop(controlled);
        assert_eq!(read.memory().used(), 0);
    }
    assert_eq!(security.tuple_locations.relation, Some(address(5)));
    assert_eq!(security.tuple_locations.get(Some("a")), Some(address(4)));
    let saved = super::super::relation_security::RelationSecurityRow::from(security.clone());
    let restored: super::super::relation_security::RelationSecurityRow =
        serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
    let super::super::relation_security::RelationSecurityRow::Bound(restored) = restored else {
        panic!("expected bound relation authority")
    };
    assert_eq!(restored.tuple_locations, security.tuple_locations);
}
