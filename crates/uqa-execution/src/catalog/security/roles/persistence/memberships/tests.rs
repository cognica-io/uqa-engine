//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::sync::Arc;
use uqa_sql::catalog::roles::RoleDefinition;
use uqa_sql::catalog::roles::{identity::RoleBinding, role_inherits};
use uqa_sql::catalog::roles::{RoleDefinitions, RoleMemberships};
use uqa_storage::{KeyValueCatalog, MemoryKeyValueStore};

fn fixture() -> (KeyValueCatalog, RoleDefinitions) {
    let catalog = KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()));
    let initial = super::super::restore_and_migrate(&catalog).unwrap();
    let mut roles = initial.roles.clone();
    add_users(&mut roles);
    super::super::persist_roles(Some(&catalog), &initial.roles, &roles).unwrap();
    (catalog, roles)
}

fn add_users(roles: &mut RoleDefinitions) {
    for (offset, name) in ["target", "member", "other_target", "other_member"]
        .into_iter()
        .enumerate()
    {
        let mut role = RoleDefinition::bootstrap();
        role.name = name.into();
        role.oid = 20_001 + offset as i64;
        role.object_id = [offset as u8 + 1; 16];
        role.attributes.clear();
        roles.insert(name.into(), role).unwrap();
    }
}

fn legacy_fixture(memberships: &str) -> (KeyValueCatalog, RoleDefinitions) {
    let catalog = KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()));
    let bootstrap = RoleDefinition::bootstrap();
    let mut roles = RoleDefinitions::try_from_iter([(bootstrap.name.clone(), bootstrap)]).unwrap();
    add_users(&mut roles);
    catalog
        .set_metadata(
            super::super::ROLES_METADATA_KEY,
            &serde_json::to_string(&roles).unwrap(),
        )
        .unwrap();
    catalog
        .set_metadata(ROLE_MEMBERSHIPS_METADATA_KEY, memberships)
        .unwrap();
    (catalog, roles)
}

fn membership(roles: &RoleDefinitions, target: &str, member: &str, oid: i64) -> RoleMembership {
    RoleMembership {
        oid,
        role: RoleBinding::from_definition(&roles[target]).unwrap(),
        member: RoleBinding::from_definition(&roles[member]).unwrap(),
        grantor: RoleBinding::from_definition(&roles["uqa"]).unwrap(),
        admin_option: false,
        inherit_option: true,
        set_option: true,
    }
}

#[test]
fn independent_membership_changes_preserve_unrelated_committed_records() {
    let (catalog, roles) = fixture();
    let first = membership(&roles, "target", "member", 30_001);
    let initial = RoleMemberships::initial_catalog();
    let mut baseline = initial.clone();
    baseline.insert(first.key(), first.clone()).unwrap();
    persist(&catalog, &initial, &baseline).unwrap();
    let second = membership(&roles, "other_target", "other_member", 30_002);
    let mut peer = baseline.clone();
    peer.insert(second.key(), second.clone()).unwrap();
    persist(&catalog, &baseline, &peer).unwrap();

    let mut private = baseline.clone();
    private
        .edit(&first.key(), |value| {
            value.admin_option = true;
            Ok(())
        })
        .unwrap()
        .unwrap();
    persist(&catalog, &baseline, &private).unwrap();
    let latest = super::super::restore(&catalog).unwrap();
    assert_eq!(latest.memberships.len(), initial.len() + 2);
    assert!(latest.memberships[&first.key()].admin_option);
    assert_eq!(latest.memberships[&second.key()], second);
    persist(&catalog, &private, &initial).unwrap();
    let latest = super::super::restore(&catalog).unwrap();
    let mut expected = initial;
    expected.insert(second.key(), second).unwrap();
    assert_eq!(latest.memberships, expected);
    assert!(catalog.get_metadata(&oid_key(first.oid)).unwrap().is_none());
    assert_eq!(
        catalog
            .get_metadata(ROLE_MEMBERSHIPS_METADATA_KEY)
            .unwrap()
            .as_deref(),
        Some(FORMAT)
    );
}

#[test]
fn membership_oid_collisions_and_invalid_candidates_fail_before_any_write() {
    let (catalog, roles) = fixture();
    let first = membership(&roles, "target", "member", 30_001);
    let second = membership(&roles, "other_target", "other_member", 30_001);
    let baseline = RoleMemberships::try_from_iter([(first.key(), first.clone())]).unwrap();
    persist(&catalog, &RoleMemberships::new(), &baseline).unwrap();
    let stored = catalog.metadata_with_prefix("").unwrap();
    for before in [RoleMemberships::new(), baseline.clone()] {
        assert_eq!(
            persist(
                &catalog,
                &before,
                &RoleMemberships::try_from_iter([(second.key(), second.clone())]).unwrap()
            )
            .unwrap_err()
            .sqlstate(),
            Some("23505")
        );
        assert_eq!(catalog.metadata_with_prefix("").unwrap(), stored);
    }
    let mut duplicate = baseline.clone();
    duplicate.insert(second.key(), second.clone()).unwrap();
    assert_eq!(
        persist(&catalog, &baseline, &duplicate)
            .unwrap_err()
            .sqlstate(),
        Some("23505")
    );
    let invalid = RoleMemberships::try_from_iter([(first.key(), second)]).unwrap();
    assert!(persist(&catalog, &baseline, &invalid).is_err());
    assert_eq!(catalog.metadata_with_prefix("").unwrap(), stored);
}

#[test]
fn membership_records_reject_malformed_markers_keys_values_and_oid_claims() {
    for corruption in 0..9 {
        let (catalog, roles) = fixture();
        let value = membership(&roles, "target", "member", 30_001);
        persist(
            &catalog,
            &RoleMemberships::new(),
            &RoleMemberships::try_from_iter([(value.key(), value.clone())]).unwrap(),
        )
        .unwrap();
        match corruption {
            0 => catalog.set_metadata(
                ROLE_MEMBERSHIPS_METADATA_KEY,
                r#"{"role_membership_catalog_format":2}"#,
            ),
            1 => catalog.delete_metadata(ROLE_MEMBERSHIPS_METADATA_KEY),
            2 => catalog.set_metadata(ROLE_MEMBERSHIPS_METADATA_KEY, "[]"),
            3 => catalog.delete_metadata(&oid_key(value.oid)),
            4 => catalog.set_metadata(&oid_key(value.oid), "absent"),
            5 => catalog.set_metadata(&oid_key(value.oid + 1), &key(&value.key())),
            6 => catalog.set_metadata(
                &format!("{PREFIX}invalid"),
                &serde_json::to_string(&value).unwrap(),
            ),
            7 => catalog.set_metadata(&key(&value.key()), "{"),
            8 => catalog.delete_metadata(&key(&value.key())),
            _ => unreachable!(),
        }
        .unwrap();
        assert!(
            super::super::restore(&catalog).is_err(),
            "corruption {corruption}"
        );
    }
}

#[test]
fn legacy_memberships_require_initial_open_and_keep_their_public_oid() {
    let legacy = r#"[{"oid":30001,"role":"target","member":"member","grantor":"uqa","admin_option":true,"inherit_option":false,"set_option":true}]"#;
    let (catalog, roles) = legacy_fixture(legacy);
    assert!(super::super::restore(&catalog)
        .err()
        .unwrap()
        .to_string()
        .contains("initial-open record migration"));
    assert_eq!(
        catalog
            .get_metadata(ROLE_MEMBERSHIPS_METADATA_KEY)
            .unwrap()
            .as_deref(),
        Some(legacy)
    );
    let restored = super::super::restore_and_migrate(&catalog).unwrap();
    let mut expected = membership(&roles, "target", "member", 30_001);
    expected.admin_option = true;
    expected.inherit_option = false;
    let mut grants = RoleMemberships::initial_catalog();
    grants.insert(expected.key(), expected).unwrap();
    assert_eq!(restored.memberships, grants);
    assert_eq!(
        restored.memberships,
        super::super::restore(&catalog).unwrap().memberships
    );
}

#[test]
fn membership_reopen_retains_dropped_endpoints_without_authorizing_their_replacements() {
    for endpoint in ["target", "member"] {
        let (catalog, roles) = fixture();
        let value = membership(&roles, "target", "member", 30_001);
        let initial = RoleMemberships::initial_catalog();
        let mut baseline = initial.clone();
        baseline.insert(value.key(), value).unwrap();
        persist(&catalog, &initial, &baseline).unwrap();
        let mut dropped = roles.clone();
        dropped.remove(endpoint).unwrap();
        super::super::persist_roles(Some(&catalog), &roles, &dropped).unwrap();
        assert_eq!(
            super::super::restore(&catalog).unwrap().memberships,
            baseline
        );
        let mut replaced = dropped.clone();
        let mut replacement = roles[endpoint].clone();
        replacement.object_id = [5; 16];
        replaced.insert(endpoint.into(), replacement).unwrap();
        super::super::persist_roles(Some(&catalog), &dropped, &replaced).unwrap();
        let restored = super::super::restore(&catalog).unwrap();
        assert_eq!(restored.memberships, baseline);
        assert!(!role_inherits(
            &restored.roles,
            &restored.memberships,
            "member",
            "target"
        ));
    }
}

#[test]
fn invalid_legacy_membership_never_leaves_partial_record_conversion() {
    let legacy = r#"[{"oid":30001,"role":"target","member":"member","grantor":"missing","admin_option":true,"inherit_option":false,"set_option":true}]"#;
    let (catalog, _) = legacy_fixture(legacy);
    let stored = catalog.metadata_with_prefix("").unwrap();
    let error = super::super::restore_and_migrate(&catalog).err().unwrap();
    assert!(error.to_string().contains("missing"), "{error}");
    assert_eq!(catalog.metadata_with_prefix("").unwrap(), stored);
}
