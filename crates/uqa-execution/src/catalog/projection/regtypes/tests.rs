//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_sql::catalog::roles::RoleDefinitions;
use uqa_sql::catalog::table_definition::SharedTableDefinition;

mod expression_metadata;
mod output_cache;
mod temporary_types;

#[test]
fn routine_pseudo_types_have_catalog_backed_names_and_reserved_identities() {
    use crate::catalog::{
        cache::RegtypeOutputCache,
        test_support::{empty_catalog, CatalogServices},
    };
    let mut snapshot = empty_catalog().snapshot().clone();
    snapshot.definitions.schemas = uqa_core::memory::RetainedValue::new(
        crate::catalog::security::BoundSchemaSecurity::initial_catalog(),
    );
    snapshot.definitions.roles = uqa_core::memory::RetainedValue::new(
        RoleDefinitions::try_from_iter([(
            "uqa".into(),
            uqa_sql::catalog::roles::RoleDefinition::bootstrap(),
        )])
        .unwrap(),
    );
    let catalog = CatalogReadView::new(snapshot);
    let services = CatalogServices::default();
    let cache = RegtypeOutputCache::default();
    let context = services.context(&catalog, &cache);
    // PostgreSQL 18.4 quotes the reserved name `any` and leaves both handler types bare.
    for (oid, name) in [
        (2276, "\"any\""),
        (2279, "trigger"),
        (3838, "event_trigger"),
    ] {
        assert_eq!(
            format_type_value(&context, &[Value::Int(oid), Value::Null]).unwrap(),
            Value::Str(name.into())
        );
        assert!(super::super::pg_catalog::builtin_type_oid_in_use(oid));
    }
}

#[test]
fn relation_name_projection_uses_immutable_metadata_without_row_readers() {
    use crate::catalog::{security::BoundTableSecurity, test_support, CatalogTableSnapshot};
    use uqa_core::RelationIdentity;
    use uqa_sql::catalog::{
        relation_oids::{RelationCatalogOids, RelationOidKind},
        roles::RoleIdentity,
    };

    let mut snapshot = test_support::empty_catalog().snapshot().clone();
    let identity = RelationIdentity::new("public", "original");
    let oids = RelationCatalogOids::legacy(RelationOidKind::Table, &[7; 16]);
    snapshot.tables.insert(
        identity.clone(),
        CatalogTableSnapshot {
            row_security: SharedTableDefinition::default(),
            dropped_attributes: Vec::new().into(),
            object_id: [7; 16],
            catalog_oids: oids,
            row_type_array_name: None.into(),
            security: Arc::new(BoundTableSecurity::owner(RoleIdentity::BOOTSTRAP)).into(),
            columns: SharedTableDefinition::default(),
            columns_declared: true,
            checks: SharedTableDefinition::default(),
            foreign_keys: Vec::new().into(),
            keys: Vec::new().into(),
            hierarchy: SharedTableDefinition::default(),
            persistence: uqa_sql::ast::RelationPersistence::Permanent,
        },
    );
    let retained = CatalogReadView::new(snapshot.clone());
    let table = snapshot.tables.remove(&identity).unwrap();
    let renamed = RelationIdentity::new("other", "renamed");
    snapshot.tables.insert(renamed.clone(), table);
    let current = CatalogReadView::new(snapshot);
    let resolution = RelationNameResolution {
        search_path: vec!["public".into()],
        temporary_schema: "pg_temp_1".into(),
        temporary_namespace_allocated: false,
        current_user: "uqa".into(),
        lookup_mode: crate::catalog::RelationLookupMode::Bound,
    };
    for (catalog, expected) in [(retained, identity), (current, renamed)] {
        let identities = relation_catalog_identities(&catalog, &resolution).unwrap();
        let table = identities
            .into_iter()
            .find(|entry| entry.oid == i64::from(oids.relation))
            .unwrap();
        assert_eq!(table.relation, expected);
        assert_eq!(table.kind, CatalogRelationKind::Table);
    }
}

#[test]
fn legacy_vector_array_type_lookup_uses_the_array_identity() {
    let mut catalog = RegtypeOutputCatalog {
        namespaces: BTreeMap::from([(11, "pg_catalog".into())]),
        classes: BTreeMap::new(),
        procs: BTreeMap::new(),
        proc_names_by_namespace: BTreeMap::new(),
        types: BTreeMap::new(),
        collations: uqa_core::memory::RetainedValue::default(),
        dependencies: crate::catalog::projection::DependencyCatalogCache::default(),
    };
    for (oid, name, array_oid, element_oid) in [
        (21, "int2", 1005, 0),
        (26, "oid", 1028, 0),
        (22, "int2vector", 1006, 21),
        (30, "oidvector", 1013, 26),
        (1006, "_int2vector", 0, 22),
        (1013, "_oidvector", 0, 30),
    ] {
        catalog.types.insert(
            oid,
            RegtypeCatalogEntry {
                is_defined: true,
                name: name.into(),
                namespace_oid: 11,
                overloaded: false,
                argument_types: vec![],
                array_oid,
                element_oid,
                length: -1,
            },
        );
    }
    let resolve = |name: &str, dimensions| {
        type_in_schema(&catalog, "pg_catalog", name)
            .and_then(|(oid, entry)| type_oid_for_dimensions(oid, entry, dimensions))
    };
    for (name, scalar, array) in [("int2vector", 22, 1006), ("oidvector", 30, 1013)] {
        assert_eq!(resolve(name, 0), Some(scalar));
        for dimensions in [1, 2] {
            assert_eq!(resolve(name, dimensions), Some(array));
            assert_eq!(resolve(&format!("_{name}"), dimensions), None);
        }
        assert_eq!(resolve(&format!("_{name}"), 0), Some(array));
    }
}

#[test]
fn type_output_qualifies_shadowed_rows_and_arrays_by_first_visible_type() {
    let mut catalog = RegtypeOutputCatalog {
        namespaces: BTreeMap::from([(20_000, "first".into()), (20_001, "second".into())]),
        classes: BTreeMap::new(),
        procs: BTreeMap::new(),
        proc_names_by_namespace: BTreeMap::new(),
        types: BTreeMap::new(),
        collations: uqa_core::memory::RetainedValue::default(),
        dependencies: crate::catalog::projection::DependencyCatalogCache::default(),
    };
    for (oid, namespace, name, array_oid, element_oid) in [
        (21_000, 20_000, "item", 21_001, 0),
        (21_001, 20_000, "_item", 0, 21_000),
        (22_000, 20_001, "item", 22_001, 0),
        (22_001, 20_001, "__item_1", 0, 22_000),
    ] {
        catalog.types.insert(
            oid,
            RegtypeCatalogEntry {
                is_defined: true,
                name: name.into(),
                namespace_oid: namespace,
                overloaded: false,
                argument_types: vec![],
                array_oid,
                element_oid,
                length: -1,
            },
        );
    }
    for (schemas, names) in [
        (
            ["first", "second"],
            ["item", "item[]", "second.item", "second.item[]"],
        ),
        (
            ["second", "first"],
            ["first.item", "first.item[]", "item", "item[]"],
        ),
    ] {
        let visibility = OutputVisibility {
            temporary_schema: String::new(),
            schemas: schemas.into_iter().map(str::to_owned).collect(),
        };
        for (oid, expected) in [21_000, 21_001, 22_000, 22_001].into_iter().zip(names) {
            assert_eq!(
                format_regtype(&visibility, &catalog, oid).as_deref(),
                Some(expected)
            );
        }
    }
}

#[test]
fn builtin_output_distinguishes_keyword_aliases_from_catalog_identifiers() {
    let mut catalog = RegtypeOutputCatalog {
        namespaces: BTreeMap::from([(11, "pg_catalog".into()), (20_000, "first".into())]),
        classes: BTreeMap::new(),
        procs: BTreeMap::new(),
        proc_names_by_namespace: BTreeMap::new(),
        types: BTreeMap::new(),
        collations: uqa_core::memory::RetainedValue::default(),
        dependencies: crate::catalog::projection::DependencyCatalogCache::default(),
    };
    for (oid, namespace, name) in [
        (25, 11, "text"),
        (23, 11, "int4"),
        (1042, 11, "bpchar"),
        (1560, 11, "bit"),
        (1562, 11, "varbit"),
        (50_001, 20_000, "text"),
        (50_002, 20_000, "int4"),
        (50_003, 20_000, "bpchar"),
    ] {
        catalog.types.insert(
            oid,
            RegtypeCatalogEntry {
                is_defined: true,
                name: name.into(),
                namespace_oid: namespace,
                overloaded: false,
                argument_types: vec![],
                array_oid: 0,
                element_oid: 0,
                length: -1,
            },
        );
    }
    let visibility = OutputVisibility {
        temporary_schema: String::new(),
        schemas: vec!["first".into(), "pg_catalog".into()],
    };
    for (oid, name) in [
        (25, "pg_catalog.text"),
        (23, "integer"),
        (1042, "character"),
        (1560, "bit"),
        (1562, "bit varying"),
    ] {
        assert_eq!(
            format_regtype(&visibility, &catalog, oid).as_deref(),
            Some(name)
        );
    }
    for (modifier, name) in [
        (Some(-1), "pg_catalog.bpchar"),
        (None, "character"),
        (Some(8), "character(4)"),
    ] {
        assert_eq!(
            format_type::format_catalog_type(&catalog, &visibility, 1042, modifier).unwrap(),
            name
        );
    }
    for (modifier, name) in [(Some(-1), "\"bit\""), (None, "bit"), (Some(3), "bit(3)")] {
        assert_eq!(
            format_type::format_catalog_type(&catalog, &visibility, 1560, modifier).unwrap(),
            name
        );
    }
}

#[test]
fn missing_retained_type_identity_uses_the_missing_type_diagnostic() {
    use crate::catalog::{
        cache::RegtypeOutputCache,
        test_support::{empty_catalog, CatalogServices},
    };
    let mut snapshot = empty_catalog().snapshot().clone();
    snapshot.definitions.schemas = uqa_core::memory::RetainedValue::new(
        crate::catalog::security::BoundSchemaSecurity::initial_catalog(),
    );
    snapshot.definitions.roles = uqa_core::memory::RetainedValue::new(
        RoleDefinitions::try_from_iter([(
            "uqa".into(),
            uqa_sql::catalog::roles::RoleDefinition::bootstrap(),
        )])
        .unwrap(),
    );
    let catalog = CatalogReadView::new(snapshot);
    let services = CatalogServices::default();
    let cache = RegtypeOutputCache::default();
    let context = services.context(&catalog, &cache);
    let mut ty = uqa_sql::ColumnType::Composite(uqa_sql::ast::CompositeTypeReference {
        schema: "public".into(),
        name: "dropped_identity".into(),
        oid: 50_001,
        array_oid: 50_002,
        relation_oid: 50_003,
    });
    for _ in 0..3 {
        let identity = ty.user_type_identity().unwrap();
        let error =
            super::super::resolve_catalog_column_type_name(&context, &identity).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42704"), "{identity}: {error}");
        assert_eq!(error.to_string(), "type with OID 50001 does not exist");
        ty = uqa_sql::ColumnType::Array(Box::new(ty));
    }
    assert_eq!(
        super::super::resolve_catalog_column_type_name(&context, "pg_catalog.int4").unwrap(),
        uqa_sql::ColumnType::Integer
    );
    let error =
        super::super::resolve_catalog_column_type_name(&context, "public.absent_type").unwrap_err();
    assert_eq!(error.sqlstate(), Some("42704"));
    assert_eq!(
        error.to_string(),
        "type \"public.absent_type\" does not exist"
    );
}
