//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::sync::Arc;
use uqa_sql::catalog::roles::RoleDefinition;
use uqa_sql::catalog::roles::RoleDefinitions;
use uqa_storage::{KeyValueCatalog, MemoryKeyValueStore};

fn fixture() -> (KeyValueCatalog, RoleDefinitions) {
    (
        KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new())),
        RoleDefinitions::try_from_iter([("uqa".into(), RoleDefinition::bootstrap())]).unwrap(),
    )
}

#[test]
fn schema_migration_binds_once_and_secondary_restore_never_writes() {
    let (catalog, mut roles) = fixture();
    let legacy = SchemaRow::legacy("public");
    catalog.save_schema_row(&legacy).unwrap();
    assert!(restore(&catalog, &roles, false)
        .unwrap_err()
        .to_string()
        .contains("initial catalog migration"));
    assert_eq!(catalog.load_schema_rows().unwrap(), [legacy]);
    let restored = restore(&catalog, &roles, true).unwrap();
    let expected = BoundSchemaSecurity {
        tuple: BoundSchemaSecurity::bootstrap("public").tuple,
        ..BoundSchemaSecurity::with_public_privileges(false)
    };
    assert_eq!(restored["public"], expected);
    let encoded = catalog.load_schema_rows().unwrap();
    assert!(matches!(encoded[0], SchemaRow::Bound(_)));
    let mut owner = roles.get("uqa").unwrap().clone();
    roles.remove("uqa").unwrap();
    owner.name = "renamed".into();
    roles.insert(owner.name.clone(), owner).unwrap();
    assert_eq!(restore(&catalog, &roles, false).unwrap(), restored);
    assert_eq!(catalog.load_schema_rows().unwrap(), encoded);
    assert_eq!(
        restored["public"].resolve(&roles).unwrap().role_owner,
        "renamed"
    );
    roles
        .edit("renamed", |value| {
            value.object_id = [9; 16];
            Ok(())
        })
        .unwrap()
        .unwrap();
    assert!(restore(&catalog, &roles, true).is_err());
    assert_eq!(catalog.load_schema_rows().unwrap(), encoded);
}

#[test]
fn all_schema_references_are_validated_before_any_legacy_conversion_is_written() {
    let (catalog, roles) = fixture();
    catalog
        .save_schema_row(&SchemaRow::legacy("a_valid"))
        .unwrap();
    let mut missing = uqa_core::catalog_schema::SchemaRow::legacy("z_invalid");
    missing.role_owner = "missing".into();
    catalog
        .save_schema_row(&SchemaRow::Legacy(missing))
        .unwrap();
    let before = catalog.load_schema_rows().unwrap();
    let metadata = catalog.metadata_with_prefix("").unwrap();
    assert!(restore(&catalog, &roles, true)
        .unwrap_err()
        .to_string()
        .contains("missing role `missing`"));
    assert_eq!(catalog.load_schema_rows().unwrap(), before);
    assert_eq!(catalog.metadata_with_prefix("").unwrap(), metadata);
}

#[test]
fn bound_role_predecessors_receive_namespace_identity_once_without_rebinding_authority() {
    let (catalog, roles) = fixture();
    let row = SchemaRow::bootstrap("old_namespace");
    catalog.save_schema_row(&row).unwrap();
    assert!(restore(&catalog, &roles, false).is_err());
    assert_eq!(catalog.load_schema_rows().unwrap(), [row]);
    let restored = restore(&catalog, &roles, true).unwrap();
    let security = &restored["old_namespace"];
    assert_eq!(
        security.namespace_oid("old_namespace"),
        uqa_sql::catalog::oids::schema_oid("old_namespace")
    );
    assert!(security.tuple.unwrap().is_valid());
    assert_eq!(security.role_owner, roles["uqa"].identity());
    assert_eq!(restore(&catalog, &roles, false).unwrap(), restored);
    assert_eq!(restore(&catalog, &roles, true).unwrap(), restored);
}

#[test]
fn duplicate_namespace_oid_or_incarnation_rejects_the_whole_migration_before_writes() {
    for same_oid in [true, false] {
        let (catalog, roles) = fixture();
        catalog
            .save_schema_row(&SchemaRow::legacy("a_legacy"))
            .unwrap();
        let mut first = BoundSchemaSecurity::bootstrap("first");
        let mut second = BoundSchemaSecurity::bootstrap("second");
        first.tuple = Some(uqa_core::catalog_schema::SchemaTupleIdentity {
            oid: 40_001,
            object_id: [1; 16],
            revision: [2; 16],
            location: None,
        });
        second.tuple = Some(uqa_core::catalog_schema::SchemaTupleIdentity {
            oid: if same_oid { 40_001 } else { 40_002 },
            object_id: if same_oid { [3; 16] } else { [1; 16] },
            revision: [4; 16],
            location: None,
        });
        catalog.save_schema_row(&first.row("first").into()).unwrap();
        catalog
            .save_schema_row(&second.row("second").into())
            .unwrap();
        let before = catalog.load_schema_rows().unwrap();
        assert!(restore(&catalog, &roles, true)
            .unwrap_err()
            .to_string()
            .contains("duplicate schema catalog identity"));
        assert_eq!(catalog.load_schema_rows().unwrap(), before);
    }
}

#[test]
fn builtin_initialization_requires_initial_restore_and_preserves_existing_authority() {
    let (catalog, mut roles) = fixture();
    let mut owner = RoleDefinition::bootstrap();
    owner.name = "namespace_owner".into();
    owner.oid = 20_000;
    owner.object_id = [7; 16];
    roles.insert(owner.name.clone(), owner.clone()).unwrap();
    let mut customized = BoundSchemaSecurity::builtin("information_schema").unwrap();
    customized.role_owner = owner.identity();
    customized.acl = None;
    customized.tuple.as_mut().unwrap().revision = [8; 16];
    customized.tuple.as_mut().unwrap().location = None;
    catalog
        .save_schema_row(&customized.row("information_schema").into())
        .unwrap();
    let before = catalog.load_schema_rows().unwrap();
    assert!(restore(&catalog, &roles, false)
        .unwrap_err()
        .to_string()
        .contains("initial catalog migration"));
    assert_eq!(catalog.load_schema_rows().unwrap(), before);
    assert_eq!(catalog.get_metadata(BUILTIN_INITIALIZED).unwrap(), None);

    let restored = restore(&catalog, &roles, true).unwrap();
    let migrated = restored["information_schema"]
        .tuple
        .unwrap()
        .location
        .unwrap();
    assert_ne!(migrated.block(), 0);
    customized.tuple.as_mut().unwrap().location = Some(migrated);
    assert_eq!(restored["information_schema"], customized);
    for name in ["pg_catalog", "ag_catalog"] {
        assert_eq!(
            restored.get(name),
            BoundSchemaSecurity::builtin(name).as_ref()
        );
    }
    let encoded = catalog.load_schema_rows().unwrap();
    assert_eq!(
        catalog
            .get_metadata(BUILTIN_INITIALIZED)
            .unwrap()
            .as_deref(),
        Some("true")
    );
    assert_eq!(restore(&catalog, &roles, false).unwrap(), restored);
    assert_eq!(restore(&catalog, &roles, true).unwrap(), restored);
    assert_eq!(catalog.load_schema_rows().unwrap(), encoded);
}

#[test]
fn initialized_catalog_never_recreates_removed_builtin_names() {
    let (catalog, roles) = fixture();
    restore(&catalog, &roles, true).unwrap();
    catalog.drop_schema("information_schema").unwrap();
    let mut renamed = BoundSchemaSecurity::builtin("ag_catalog").unwrap();
    renamed.tuple.as_mut().unwrap().revision = [9; 16];
    renamed.tuple.as_mut().unwrap().location = uqa_core::TupleLocation::new(4, 1);
    catalog.drop_schema("ag_catalog").unwrap();
    catalog
        .save_schema_row(&renamed.row("renamed_catalog").into())
        .unwrap();
    let before = catalog.load_schema_rows().unwrap();
    for allow_migration in [false, true] {
        let restored = restore(&catalog, &roles, allow_migration).unwrap();
        assert!(!restored.contains_key("information_schema"));
        assert!(!restored.contains_key("ag_catalog"));
        assert_eq!(restored["renamed_catalog"], renamed);
        assert_eq!(catalog.load_schema_rows().unwrap(), before);
    }
}

#[test]
fn builtin_identity_conflicts_reject_all_initialization_before_writes() {
    for same_oid in [true, false] {
        let (catalog, roles) = fixture();
        catalog
            .save_schema_row(&SchemaRow::legacy("legacy"))
            .unwrap();
        let mut conflicting = BoundSchemaSecurity::builtin("information_schema").unwrap();
        conflicting.tuple.as_mut().unwrap().location = None;
        if same_oid {
            conflicting.tuple.as_mut().unwrap().object_id = [8; 16];
        } else {
            conflicting.tuple.as_mut().unwrap().oid = 40_000;
        }
        catalog
            .save_schema_row(&conflicting.row("conflicting").into())
            .unwrap();
        let before = catalog.load_schema_rows().unwrap();
        assert!(restore(&catalog, &roles, true)
            .unwrap_err()
            .to_string()
            .contains("duplicate schema catalog identity"));
        assert_eq!(catalog.load_schema_rows().unwrap(), before);
        assert_eq!(catalog.get_metadata(BUILTIN_INITIALIZED).unwrap(), None);
    }
}

#[test]
fn image_accepts_only_original_bootstrap_slots_and_reserved_dynamic_locations() {
    use crate::catalog::identity::tuple_heap::CatalogTupleHeap;
    use uqa_core::TupleLocation;
    use uqa_sql::catalog::{SystemRelation, VirtualRelation};

    let floor = TupleLocation::new(2, 3).unwrap();
    let heap = CatalogTupleHeap::new(
        SystemRelation::Projected(VirtualRelation::PgNamespace),
        Some(floor),
    );
    let initial = BoundSchemaSecurity::bootstrap("public").tuple.unwrap();
    assert_eq!(
        restore_image_tuple("public", Some(initial), Some(floor), &heap).unwrap(),
        initial
    );
    for (name, tuple) in [
        ("other", initial),
        (
            "public",
            uqa_core::catalog_schema::SchemaTupleIdentity {
                location: TupleLocation::new(0, 2),
                ..initial
            },
        ),
        (
            "public",
            uqa_core::catalog_schema::SchemaTupleIdentity {
                revision: [99; 16],
                ..initial
            },
        ),
    ] {
        let error = restore_image_tuple(name, Some(tuple), Some(floor), &heap).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("invalid bootstrap namespace tuple location"),
            "{error}"
        );
    }
    for (offset, accepted) in [(3, true), (4, false)] {
        let mut tuple = BoundSchemaSecurity::bootstrap("tenant").tuple.unwrap();
        tuple.location = TupleLocation::new(2, offset);
        assert_eq!(
            restore_image_tuple("tenant", Some(tuple), Some(floor), &heap).is_ok(),
            accepted
        );
    }
    assert_eq!(heap.allocation_end(), Some(floor));
}
