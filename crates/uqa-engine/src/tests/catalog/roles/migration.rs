//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Role record conversion shares initial restoration's rollback boundary.

use crate::{
    tests::relation_lock_support::{sessions, sql},
    Engine,
};
use std::sync::Arc;
use uqa_execution::catalog::security::roles::persistence::{
    persist_memberships, persist_roles, ROLE_MEMBERSHIPS_METADATA_KEY,
};
use uqa_sql::catalog::roles::{restoration::NamedRoleMembership, RoleMemberships};

#[test]
fn role_record_migration_preserves_legacy_oids_and_rolls_back_on_later_restore_failure() {
    for provider in 0..3 {
        let (_directory, first, second) = sessions(provider);
        sql(&first, "CREATE ROLE legacy LOGIN CONNECTION LIMIT 7; CREATE ROLE member; GRANT legacy TO member");
        let expected = first.durable.roles.snapshot();
        let memberships = first.durable.role_memberships.snapshot();
        let legacy = serde_json::to_string(expected.as_ref()).unwrap();
        let factory = Arc::clone(first.storage.provider.as_ref().unwrap());
        let raw = factory.open_session().unwrap();
        raw.backend.begin_transaction().unwrap();
        for prefix in ["uqa.sql.role.v1:", "uqa.sql.role_oid.v1:"] {
            for (key, _) in raw.catalog.metadata_with_prefix(prefix).unwrap() {
                raw.catalog.delete_metadata(&key).unwrap();
            }
        }
        raw.catalog.set_metadata("sql_roles_json", &legacy).unwrap();
        raw.backend.commit_transaction().unwrap();
        let Err(error) = first.new_session() else {
            panic!("secondary role restoration must not migrate legacy records");
        };
        assert!(
            error.to_string().contains("initial-open record migration"),
            "{error}"
        );
        raw.catalog.set_metadata("sql_functions_json", "{").unwrap();
        drop(second);
        drop(first);
        let Err(error) = Engine::from_persistent_provider(Arc::clone(&factory)) else {
            panic!("initial restoration accepted malformed function metadata");
        };
        assert!(error.to_string().contains("EOF"), "{error}");
        assert_eq!(
            raw.catalog.get_metadata("sql_roles_json").unwrap(),
            Some(legacy)
        );
        for prefix in ["uqa.sql.role.v1:", "uqa.sql.role_oid.v1:"] {
            assert_eq!(raw.catalog.metadata_with_prefix(prefix).unwrap().len(), 0);
        }
        raw.catalog.delete_metadata("sql_functions_json").unwrap();
        let reopened = Engine::from_persistent_provider(factory).unwrap();
        assert_eq!(*reopened.durable.roles.read(), *expected);
        assert_eq!(*reopened.durable.role_memberships.read(), *memberships);
        assert_eq!(
            raw.catalog
                .get_metadata("sql_roles_json")
                .unwrap()
                .as_deref(),
            Some(r#"{"role_catalog_format":4}"#)
        );
    }
}

fn write_legacy_named_grants(
    catalog: &dyn uqa_storage::CatalogFacade,
    memberships: &RoleMemberships,
) -> Vec<NamedRoleMembership> {
    persist_memberships(Some(catalog), memberships, &RoleMemberships::new()).unwrap();
    let initial_grants = RoleMemberships::initial_catalog();
    let legacy_grants = memberships
        .values()
        .filter(|grant| !initial_grants.contains_key(&grant.key()))
        .map(|grant| NamedRoleMembership {
            oid: grant.oid,
            role: grant.role.name.clone(),
            member: grant.member.name.clone(),
            grantor: grant.grantor.name.clone(),
            admin_option: grant.admin_option,
            inherit_option: grant.inherit_option,
            set_option: grant.set_option,
        })
        .collect::<Vec<_>>();
    let membership_json = serde_json::to_string(&legacy_grants).unwrap();
    catalog
        .set_metadata(ROLE_MEMBERSHIPS_METADATA_KEY, &membership_json)
        .unwrap();
    legacy_grants
}

#[test]
fn role_incarnation_migration_rolls_back_with_initial_catalog_restoration() {
    use uqa_core::catalog_role::PredefinedRole;

    for provider in 0..3 {
        let (_directory, first, second) = sessions(provider);
        sql(
            &first,
            "CREATE ROLE legacy; CREATE ROLE member; GRANT legacy TO member",
        );
        let expected = first.durable.roles.snapshot();
        let memberships = first.durable.role_memberships.snapshot();
        let factory = Arc::clone(first.storage.provider.as_ref().unwrap());
        let raw = factory.open_session().unwrap();
        raw.backend.begin_transaction().unwrap();
        // Catalogs from before role incarnations contain the bootstrap role, user roles, and grants identified by name.
        let mut legacy_roles = expected.as_ref().clone();
        for role in PredefinedRole::ALL {
            if *role != PredefinedRole::BOOTSTRAP {
                legacy_roles.remove(role.name).unwrap();
            }
        }
        let catalog = raw.catalog.as_ref();
        persist_roles(Some(catalog), &expected, &legacy_roles).unwrap();
        let legacy_grants = write_legacy_named_grants(catalog, &memberships);
        assert_eq!(legacy_grants.len(), 1);
        let mut legacy = Vec::new();
        for (key, json) in raw
            .catalog
            .metadata_with_prefix("uqa.sql.role.v1:")
            .unwrap()
        {
            let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
            value.as_object_mut().unwrap().remove("object_id");
            let json = value.to_string();
            raw.catalog.set_metadata(&key, &json).unwrap();
            legacy.push((key, json));
        }
        raw.catalog
            .set_metadata("sql_roles_json", r#"{"role_catalog_format":1}"#)
            .unwrap();
        raw.backend.commit_transaction().unwrap();
        assert!(first
            .new_session()
            .err()
            .unwrap()
            .to_string()
            .contains("initial-open record migration"));
        raw.catalog.set_metadata("sql_functions_json", "{").unwrap();
        drop(second);
        drop(first);
        let Err(error) = Engine::from_persistent_provider(Arc::clone(&factory)) else {
            panic!("initial restoration accepted malformed function metadata");
        };
        assert!(error.to_string().contains("EOF"), "{error}");
        assert_eq!(
            raw.catalog
                .get_metadata("sql_roles_json")
                .unwrap()
                .as_deref(),
            Some(r#"{"role_catalog_format":1}"#)
        );
        assert_eq!(
            raw.catalog
                .metadata_with_prefix("uqa.sql.role.v1:")
                .unwrap(),
            legacy
        );
        assert_eq!(
            catalog.get_metadata(ROLE_MEMBERSHIPS_METADATA_KEY).unwrap(),
            Some(serde_json::to_string(&legacy_grants).unwrap())
        );
        raw.catalog.delete_metadata("sql_functions_json").unwrap();
        let reopened = Engine::from_persistent_provider(Arc::clone(&factory)).unwrap();
        assert_eq!(reopened.durable.roles.read().len(), expected.len());
        for (name, role) in reopened.durable.roles.read().iter() {
            assert_eq!(role.oid, expected[name].oid);
            assert_ne!(role.object_id, [0; 16]);
        }
        let roles = reopened.durable.roles.snapshot();
        let mut restored_grants =
            uqa_sql::catalog::roles::restoration::restore_named_role_memberships(
                &roles,
                legacy_grants,
            )
            .unwrap();
        restored_grants.install_initial_grants(&roles).unwrap();
        assert_eq!(*reopened.durable.role_memberships.read(), restored_grants);
        assert_eq!(
            sql(
                &reopened,
                "SELECT pg_has_role('member', 'legacy', 'MEMBER')"
            )
            .value_at(0, 0),
            Some(&uqa_core::Value::Bool(true))
        );
        drop(reopened);
        let reopened = Engine::from_persistent_provider(factory).unwrap();
        assert_eq!(*reopened.durable.roles.read(), *roles);
        assert_eq!(*reopened.durable.role_memberships.read(), restored_grants);
    }
}

#[test]
fn role_tuple_revision_conversion_rolls_back_with_later_catalog_restoration() {
    for provider in 0..3 {
        let (_directory, first, second) = sessions(provider);
        sql(
            &first,
            "CREATE ROLE legacy LOGIN; CREATE ROLE member; GRANT legacy TO member",
        );
        let expected = first.durable.roles.snapshot();
        let memberships = first.durable.role_memberships.snapshot();
        let factory = Arc::clone(first.storage.provider.as_ref().unwrap());
        let raw = factory.open_session().unwrap();
        raw.backend.begin_transaction().unwrap();
        let mut legacy = Vec::new();
        for (key, json) in raw
            .catalog
            .metadata_with_prefix("uqa.sql.role.v1:")
            .unwrap()
        {
            let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
            value.as_object_mut().unwrap().remove("revision");
            let json = value.to_string();
            raw.catalog.set_metadata(&key, &json).unwrap();
            legacy.push((key, json));
        }
        raw.catalog
            .set_metadata("sql_roles_json", r#"{"role_catalog_format":2}"#)
            .unwrap();
        raw.backend.commit_transaction().unwrap();
        assert!(first.new_session().is_err());
        let routines = raw
            .catalog
            .get_metadata("sql_functions_json")
            .unwrap()
            .unwrap();
        raw.catalog.set_metadata("sql_functions_json", "{").unwrap();
        drop(second);
        drop(first);
        assert!(Engine::from_persistent_provider(Arc::clone(&factory)).is_err());
        assert_eq!(
            raw.catalog
                .get_metadata("sql_roles_json")
                .unwrap()
                .as_deref(),
            Some(r#"{"role_catalog_format":2}"#)
        );
        assert_eq!(
            raw.catalog
                .metadata_with_prefix("uqa.sql.role.v1:")
                .unwrap(),
            legacy
        );
        raw.catalog
            .set_metadata("sql_functions_json", &routines)
            .unwrap();
        let restored = Engine::from_persistent_provider(factory).unwrap();
        assert_eq!(*restored.durable.roles.read(), *expected);
        assert_eq!(*restored.durable.role_memberships.read(), *memberships);
        sql(&restored, "ALTER ROLE legacy NOLOGIN");
        assert_eq!(restored.durable.roles.read()["legacy"].revision, 2);
    }
}
