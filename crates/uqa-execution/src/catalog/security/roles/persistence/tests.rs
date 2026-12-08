//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::sync::Arc;
use uqa_sql::catalog::roles::RoleDefinitions;
use uqa_storage::{KeyValueCatalog, MemoryKeyValueStore};

#[test]
fn role_name_moves_update_the_original_oid_claim_without_rewriting_other_roles() {
    let catalog = KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()));
    let initial = restore_and_migrate(&catalog).unwrap().roles;
    let mut before = initial.clone();
    let mut reader = RoleDefinition::bootstrap();
    reader.name = "reader".into();
    reader.oid = 20_001;
    reader.object_id = [1; 16];
    before.insert(reader.name.clone(), reader).unwrap();
    persist_roles(Some(&catalog), &initial, &before).unwrap();
    let reader_row = catalog.get_metadata(&records::role_key("reader")).unwrap();
    let mut after = before.clone();
    let mut bootstrap = after.get("uqa").unwrap().clone();
    after.remove("uqa").unwrap();
    bootstrap.name = "renamed".into();
    bootstrap.advance_revision().unwrap();
    after.insert(bootstrap.name.clone(), bootstrap).unwrap();
    persist_roles(Some(&catalog), &before, &after).unwrap();
    assert_eq!(
        catalog
            .get_metadata("uqa.sql.role_oid.v1:10")
            .unwrap()
            .as_deref(),
        Some("renamed")
    );
    assert_eq!(
        catalog.get_metadata(&records::role_key("uqa")).unwrap(),
        None
    );
    assert_eq!(
        catalog.get_metadata(&records::role_key("reader")).unwrap(),
        reader_row
    );
    assert_eq!(restore(&catalog).unwrap().roles, after);
    let before = after.clone();
    let mut replacement = RoleDefinition::bootstrap();
    replacement.oid = 20_002;
    replacement.object_id = [2; 16];
    after.insert("uqa".into(), replacement).unwrap();
    persist_roles(Some(&catalog), &before, &after).unwrap();
    assert_eq!(restore_and_migrate(&catalog).unwrap().roles, after);
    let before = after.clone();
    let mut impostor = after.get("reader").unwrap().clone();
    after.remove("reader").unwrap();
    impostor.name = "impostor".into();
    impostor.object_id = [3; 16];
    after.insert(impostor.name.clone(), impostor).unwrap();
    assert_eq!(
        persist_roles(Some(&catalog), &before, &after)
            .unwrap_err()
            .sqlstate(),
        Some("23505")
    );
    assert_eq!(restore(&catalog).unwrap().roles, before);
}

#[test]
fn role_metadata_restoration_preserves_legacy_values_and_round_trips_membership_keys() {
    let catalog = KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()));
    let initial = restore_and_migrate(&catalog).unwrap();
    assert_eq!(initial.roles, RoleDefinitions::initial_catalog());
    assert_eq!(initial.memberships, RoleMemberships::initial_catalog());
    let catalog = KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()));
    catalog
        .set_metadata(
            "sql_roles_json",
            r#"{"reader":{"oid":20001,"name":"reader","attributes":[],"connection_limit":-1}}"#,
        )
        .unwrap();
    catalog.set_metadata("sql_role_memberships_json", r#"[{"oid":2500000001,"role":"reader","member":"uqa","grantor":"uqa","admin_option":true,"inherit_option":false,"set_option":true}]"#).unwrap();
    let restored = restore_and_migrate(&catalog).unwrap();
    assert_eq!(restored.roles["reader"].oid, 20_001);
    assert_eq!(restored.roles["uqa"].oid, 10);
    let entry = restored
        .memberships
        .values()
        .find(|grant| grant.role.identity() == restored.roles["reader"].identity())
        .unwrap();
    assert_eq!(entry.oid, 2_500_000_001);
    assert!(entry.admin_option && entry.set_option && !entry.inherit_option);
    assert_eq!(restored.memberships.get(&entry.key()), Some(entry));
    assert!(serde_json::from_str::<RoleDefinitions>(
        &catalog.get_metadata(ROLES_METADATA_KEY).unwrap().unwrap()
    )
    .is_err());
    let destination = KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()));
    let initial = restore_and_migrate(&destination).unwrap();
    persist_roles(Some(&destination), &initial.roles, &restored.roles).unwrap();
    persist_memberships(
        Some(&destination),
        &initial.memberships,
        &restored.memberships,
    )
    .unwrap();
    let reopened = restore(&destination).unwrap();
    assert_eq!(reopened.roles, restored.roles);
    assert_eq!(reopened.memberships, restored.memberships);
}

#[test]
fn role_definition_records_gain_stable_incarnations_only_during_initial_open() {
    let catalog = KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()));
    let bootstrap = RoleDefinition::bootstrap();
    let mut role = bootstrap.clone();
    role.name = "legacy".into();
    role.oid = 20_001;
    role.object_id = [1; 16];
    for role in [bootstrap, role] {
        let name = &role.name;
        let mut value = serde_json::to_value(&role).unwrap();
        value.as_object_mut().unwrap().remove("object_id");
        catalog
            .set_metadata(&records::role_key(name), &value.to_string())
            .unwrap();
        catalog
            .set_metadata(&format!("uqa.sql.role_oid.v1:{}", role.oid), name)
            .unwrap();
    }
    catalog
        .set_metadata(ROLES_METADATA_KEY, r#"{"role_catalog_format":1}"#)
        .unwrap();
    assert!(restore(&catalog)
        .err()
        .unwrap()
        .to_string()
        .contains("initial-open record migration"));
    let initial = restore_and_migrate(&catalog).unwrap();
    assert_eq!(initial.roles["legacy"].oid, 20_001);
    assert_ne!(initial.roles["legacy"].object_id, [0; 16]);
    assert_eq!(initial.roles["uqa"], RoleDefinition::bootstrap());
    assert_eq!(restore(&catalog).unwrap().roles, initial.roles);
    catalog
        .set_metadata(
            "uqa.sql.role.v1:legacy",
            r#"{"oid":20001,"name":"legacy","attributes":[],"connection_limit":-1}"#,
        )
        .unwrap();
    assert!(restore_and_migrate(&catalog)
        .err()
        .unwrap()
        .to_string()
        .contains("has no object identity"));
}

#[test]
fn role_tuple_revisions_convert_only_legacy_records_and_preserve_current_versions() {
    let catalog = KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()));
    let original = restore_and_migrate(&catalog).unwrap().roles;
    for (name, role) in &original {
        let mut value = serde_json::to_value(role).unwrap();
        value.as_object_mut().unwrap().remove("revision");
        catalog
            .set_metadata(&records::role_key(name), &value.to_string())
            .unwrap();
    }
    catalog
        .set_metadata(ROLES_METADATA_KEY, r#"{"role_catalog_format":2}"#)
        .unwrap();
    let legacy = catalog.metadata_with_prefix(records::ROLE_PREFIX).unwrap();
    assert!(restore(&catalog).is_err());
    assert_eq!(
        catalog.metadata_with_prefix(records::ROLE_PREFIX).unwrap(),
        legacy
    );
    let migrated = restore_and_migrate(&catalog).unwrap().roles;
    assert_eq!(migrated, original);
    assert_eq!(
        catalog.get_metadata(ROLES_METADATA_KEY).unwrap().as_deref(),
        Some(r#"{"role_catalog_format":4}"#)
    );
    let mut changed = migrated.clone();
    changed
        .edit("uqa", |value| {
            value.advance_revision().unwrap();
            Ok(())
        })
        .unwrap()
        .unwrap();
    persist_roles(Some(&catalog), &migrated, &changed).unwrap();
    assert_eq!(restore(&catalog).unwrap().roles["uqa"].revision, 2);
    assert_eq!(
        restore_and_migrate(&catalog).unwrap().roles["uqa"].revision,
        2
    );
    for missing in [false, true] {
        let mut value = serde_json::to_value(&changed["uqa"]).unwrap();
        if missing {
            value.as_object_mut().unwrap().remove("revision");
        } else {
            value["revision"] = 0.into();
        }
        let json = value.to_string();
        catalog.set_metadata("uqa.sql.role.v1:uqa", &json).unwrap();
        assert!(restore(&catalog).is_err());
        assert!(restore_and_migrate(&catalog).is_err());
        assert_eq!(
            catalog.get_metadata("uqa.sql.role.v1:uqa").unwrap(),
            Some(json)
        );
    }
}

#[test]
fn role_metadata_restoration_validates_definitions_before_loading_memberships() {
    let catalog = KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()));
    catalog
        .set_metadata(
            "sql_roles_json",
            r#"{"wrong":{"oid":20001,"name":"reader","attributes":[],"connection_limit":-1}}"#,
        )
        .unwrap();
    catalog
        .set_metadata("sql_role_memberships_json", "{")
        .unwrap();
    assert!(
        matches!(restore(&catalog), Err(StorageBackendError::Other(message)) if message == "persisted role key `wrong` does not match role name `reader`")
    );
    catalog.set_metadata(ROLES_METADATA_KEY, "{}").unwrap();
    assert!(restore(&catalog).is_err());
    catalog.set_metadata("sql_role_memberships_json", r#"[{"oid":2500000001,"role":"missing","member":"uqa","grantor":"uqa","admin_option":false,"inherit_option":true,"set_option":true}]"#).unwrap();
    assert!(
        matches!(restore(&catalog), Err(StorageBackendError::Other(message)) if message.contains("missing role or grantor"))
    );
}

#[test]
fn attached_role_snapshot_requires_the_database_catalog_record() {
    use crate::catalog::security::database_lifecycle;
    let catalog = KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()));
    let values = restore_and_migrate(&catalog).unwrap();
    let database = DatabaseAuthority::bootstrap();
    assert!(
        matches!(RoleCatalogSnapshot::read(&catalog, &database), Err(StorageBackendError::Other(message)) if message.contains("initial catalog migration"))
    );
    assert!(catalog
        .get_metadata(database_lifecycle::DATABASE_SECURITY_METADATA_KEY)
        .unwrap()
        .is_none());

    let initialized =
        database_lifecycle::restore(&catalog, &values.roles, true, &database).unwrap();
    let snapshot = RoleCatalogSnapshot::read(&catalog, &database).unwrap();
    assert_eq!(snapshot.current_database(), Some(initialized.as_ref()));
}

#[test]
fn unchanged_role_metadata_uses_the_committed_catalog_instead_of_stale_session_values() {
    let catalog = KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()));
    let values = restore_and_migrate(&catalog).unwrap();
    let current = RoleCatalogSnapshot {
        database: uqa_core::memory::RetainedValue::new(
            uqa_sql::catalog::security::database::DatabaseAuthority::bootstrap(),
        ),
        roles: uqa_core::memory::RetainedValue::new(values.roles),
        memberships: uqa_core::memory::RetainedValue::new(values.memberships),
    };
    let mut roles = (*current.roles).clone();
    let mut extra = RoleDefinition::bootstrap();
    extra.name = "committed".into();
    extra.oid = 20_001;
    extra.object_id = [1; 16];
    roles.insert(extra.name.clone(), extra).unwrap();
    persist_roles(Some(&catalog), &current.roles, &roles).unwrap();
    let values = restore(&catalog).unwrap();
    let latest = RoleCatalogSnapshot {
        database: uqa_core::memory::RetainedValue::new(
            uqa_sql::catalog::security::database::DatabaseAuthority::bootstrap(),
        ),
        roles: uqa_core::memory::RetainedValue::new(values.roles),
        memberships: uqa_core::memory::RetainedValue::new(values.memberships),
    }
    .merge_private(Some(&catalog), &current)
    .unwrap();
    assert!(latest.roles.contains_key("committed"));
    assert!(!current.roles.contains_key("committed"));
}

#[test]
fn role_migration_validates_memberships_before_replacing_legacy_metadata() {
    let catalog = KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()));
    catalog.set_metadata(ROLES_METADATA_KEY, "{}").unwrap();
    catalog
        .set_metadata(ROLE_MEMBERSHIPS_METADATA_KEY, "{")
        .unwrap();
    assert!(restore_and_migrate(&catalog).is_err());
    assert_eq!(
        catalog.get_metadata(ROLES_METADATA_KEY).unwrap().as_deref(),
        Some("{}")
    );
    assert_eq!(
        catalog
            .metadata_with_prefix(records::ROLE_PREFIX)
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn predefined_installation_rejects_conflicts_before_publishing_system_authority() {
    use uqa_core::catalog_role::PredefinedRole;
    let system = PredefinedRole::READ_ALL_DATA;
    let initial_grants = RoleMemberships::initial_catalog();
    let grant_oid = initial_grants.values().next().unwrap().oid;
    for (name, oid, legacy_grants, diagnostic) in [
        (
            system.name,
            20_001,
            Vec::new(),
            "conflicts with a PostgreSQL predefined role",
        ),
        ("ordinary", system.identity.oid, Vec::new(), "is duplicated"),
        (
            "ordinary",
            20_001,
            vec![("ordinary", grant_oid)],
            "membership OID",
        ),
        (
            "ordinary",
            20_001,
            vec![(system.name, 30_001)],
            "has a missing role or grantor",
        ),
    ] {
        let catalog = KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()));
        let mut ordinary = RoleDefinition::bootstrap();
        ordinary.name = name.into();
        ordinary.oid = oid;
        ordinary.object_id = [55; 16];
        let roles = RoleDefinitions::try_from_iter([(name.to_owned(), ordinary)]).unwrap();
        let memberships = legacy_grants
            .into_iter()
            .map(|(role, oid)| restoration::NamedRoleMembership {
                oid,
                role: role.into(),
                member: "uqa".into(),
                grantor: "uqa".into(),
                admin_option: false,
                inherit_option: true,
                set_option: true,
            })
            .collect::<Vec<_>>();
        catalog
            .set_metadata(ROLES_METADATA_KEY, &serde_json::to_string(&roles).unwrap())
            .unwrap();
        catalog
            .set_metadata(
                ROLE_MEMBERSHIPS_METADATA_KEY,
                &serde_json::to_string(&memberships).unwrap(),
            )
            .unwrap();
        let before = catalog.metadata_with_prefix("").unwrap();
        let error = restore_and_migrate(&catalog).err().unwrap();
        assert!(error.to_string().contains(diagnostic), "{error}");
        assert_eq!(catalog.metadata_with_prefix("").unwrap(), before);
    }
}

#[test]
fn read_only_role_restoration_requires_completed_initial_migration() {
    let catalog = KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()));
    catalog.set_metadata(ROLES_METADATA_KEY, "{}").unwrap();
    assert!(restore(&catalog)
        .err()
        .unwrap()
        .to_string()
        .contains("initial-open record migration"));
    assert_eq!(
        catalog.get_metadata(ROLES_METADATA_KEY).unwrap().as_deref(),
        Some("{}")
    );
    assert_eq!(
        catalog
            .metadata_with_prefix(records::ROLE_PREFIX)
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn role_records_validate_format_name_and_oid_ownership() {
    for corruption in 0..6 {
        let catalog = KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()));
        restore_and_migrate(&catalog).unwrap();
        match corruption {
            0 => catalog.set_metadata(ROLES_METADATA_KEY, r#"{"role_catalog_format":5}"#),
            1 => catalog.delete_metadata("uqa.sql.role_oid.v1:10"),
            2 => catalog.set_metadata("uqa.sql.role_oid.v1:10", "absent"),
            3 => catalog.set_metadata(
                "uqa.sql.role.v1:other",
                &serde_json::to_string(&RoleDefinition::bootstrap()).unwrap(),
            ),
            4 => catalog.set_metadata(ROLES_METADATA_KEY, "{}"),
            5 => catalog.delete_metadata("uqa.sql.role.v1:uqa"),
            _ => unreachable!(),
        }
        .unwrap();
        assert!(restore(&catalog).is_err(), "corruption {corruption}");
    }
}

#[test]
fn role_records_keep_literal_names_and_reject_reassigned_oids_before_writing() {
    let catalog = KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()));
    let before = restore_and_migrate(&catalog).unwrap().roles;
    let mut after = before.clone();
    for (offset, name) in ["role_catalog_format", "a:%_日本語", "a:%_日本語:suffix"]
        .into_iter()
        .enumerate()
    {
        let mut role = RoleDefinition::bootstrap();
        role.name = name.into();
        role.oid = 20_001 + offset as i64;
        role.object_id = [offset as u8 + 1; 16];
        after.insert(name.into(), role).unwrap();
    }
    persist_roles(Some(&catalog), &before, &after).unwrap();
    assert_eq!(restore(&catalog).unwrap().roles, after);
    let mut collision = after.clone();
    let mut role = after["a:%_日本語"].clone();
    role.name = "collision".into();
    collision.insert(role.name.clone(), role).unwrap();
    assert_eq!(
        persist_roles(Some(&catalog), &after, &collision)
            .unwrap_err()
            .sqlstate(),
        Some("23505")
    );
    assert_eq!(restore(&catalog).unwrap().roles, after);
    let mut same_candidate = after.clone();
    for name in ["fresh_one", "fresh_two"] {
        let mut role = RoleDefinition::bootstrap();
        role.name = name.into();
        role.oid = 30_000;
        same_candidate.insert(name.into(), role).unwrap();
    }
    assert_eq!(
        persist_roles(Some(&catalog), &after, &same_candidate)
            .unwrap_err()
            .sqlstate(),
        Some("23505")
    );
    assert_eq!(restore(&catalog).unwrap().roles, after);
    let mut deleted = after.clone();
    deleted.remove("a:%_日本語").unwrap();
    persist_roles(Some(&catalog), &after, &deleted).unwrap();
    assert_eq!(restore(&catalog).unwrap().roles, deleted);
    assert!(catalog
        .get_metadata("uqa.sql.role.v1:a:%_日本語")
        .unwrap()
        .is_none());
    assert!(catalog
        .get_metadata("uqa.sql.role_oid.v1:20002")
        .unwrap()
        .is_none());
}
