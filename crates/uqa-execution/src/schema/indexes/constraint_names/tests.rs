//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::sync::Arc;
use uqa_sql::catalog::table_definition::SharedTableDefinition;

mod input;
mod projection;

fn fixture() -> (TableSchema, TableConstraintSet, KeyConstraintNames) {
    let key: TableKeyConstraint = serde_json::from_value(serde_json::json!({
        "name": "original", "columns": ["v"], "kind": "Unique",
        "catalog_identity": {"object_id": vec![3; 16], "oid": 16384}
    }))
    .unwrap();
    let constraints = TableConstraintSet {
        key_constraints: vec![key],
        ..Default::default()
    };
    let schema = TableSchema {
        relation: RelationIdentity::new("public", "t"),
        security: uqa_storage::RelationSecurityRow::legacy("uqa"),
        object_id: [1; 16],
        storage_generation: [2; 16],
        analyzer_json: "{}".into(),
        fts_fields: Vec::new(),
        vector_fields: Vec::new(),
        columns_json: "[]".into(),
        constraints_json: encode(&constraints).unwrap(),
    };
    let names = KeyConstraintNames {
        names: Some(OwnedMap::from_iter([(
            [3; 16],
            KeyName {
                table: schema.relation.clone(),
                table_object_id: schema.object_id,
                name: "current".into(),
                _memory: None,
            },
        )])),
    };
    (schema, constraints, names)
}

#[test]
fn structural_storage_rehydrates_the_current_owned_name_without_changing_identity() {
    let (schema, mut expected, names) = fixture();
    let stored: TableConstraintSet = serde_json::from_str(&schema.constraints_json).unwrap();
    assert!(stored.key_constraints[0].name.is_none());
    expected.key_constraints[0].name = Some("current".into());
    assert_eq!(
        serde_json::to_value(names.decode(&schema).unwrap()).unwrap(),
        serde_json::to_value(expected).unwrap(),
    );
}

#[test]
fn missing_recreated_or_redundant_name_owners_are_rejected() {
    let (schema, constraints, mut names) = fixture();
    let mut recreated = schema.clone();
    recreated.object_id = [4; 16];
    assert!(names.decode(&recreated).is_err());
    let mut duplicated = schema.clone();
    duplicated.constraints_json = serde_json::to_string(&constraints).unwrap();
    assert!(names.decode(&duplicated).is_err());
    names.names.as_mut().unwrap().clear();
    assert!(names.decode(&schema).is_err());
}

#[test]
fn a_legacy_declaration_keeps_its_name_until_registry_conversion() {
    let (mut schema, constraints, _) = fixture();
    let names = KeyConstraintNames { names: None };
    schema.constraints_json = names.encode(&constraints).unwrap();
    assert_eq!(
        serde_json::to_value(names.decode(&schema).unwrap()).unwrap(),
        serde_json::to_value(constraints).unwrap(),
    );
}

#[test]
fn catalog_encoding_keeps_names_until_the_registry_owns_them() {
    let (_, mut constraints, _) = fixture();
    constraints.hierarchy.partition_inherited_key_constraints = constraints.key_constraints.clone();
    let catalog =
        uqa_storage::KeyValueCatalog::new(Arc::new(uqa_storage::MemoryKeyValueStore::new()));
    let original = serde_json::to_value(&constraints).unwrap();

    for version in [None, Some("1"), Some("2")] {
        if let Some(version) = version {
            catalog.set_metadata(REGISTRY_VERSION, version).unwrap();
        }
        let encoded = encode_for_catalog(&catalog, &constraints).unwrap();
        let stored: TableConstraintSet = serde_json::from_str(&encoded).unwrap();
        let mut expected = constraints.clone();
        if version == Some("2") {
            expected.key_constraints[0].name = None;
            expected.hierarchy.partition_inherited_key_constraints[0].name = None;
        }
        assert_eq!(
            serde_json::to_value(stored).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
        assert_eq!(serde_json::to_value(&constraints).unwrap(), original);
    }

    catalog.set_metadata(REGISTRY_VERSION, "3").unwrap();
    assert!(encode_for_catalog(&catalog, &constraints).is_err());
    assert!(KeyConstraintNames::load(&catalog).is_err());
}

#[test]
fn candidate_names_follow_catalog_identity_without_replacing_key_structure() {
    let (_, mut candidate, _) = fixture();
    let mut current_key = candidate.key_constraints[0].clone();
    current_key.name = Some("renamed".into());
    candidate.hierarchy.partition_inherited_key_constraints = candidate.key_constraints.clone();
    let mut added = candidate.key_constraints[0].clone();
    added.catalog_identity.as_mut().unwrap().object_id = [4; 16];
    added.name = Some("new_key".into());
    candidate.key_constraints.push(added.clone());
    candidate.key_constraints[0].columns = vec!["new_column".into()];
    let current = crate::catalog::CatalogTableSnapshot {
        storage_options: uqa_sql::catalog::table_metadata::SharedTableMetadata::default(),
        row_security: SharedTableDefinition::default(),
        dropped_attributes: Vec::new().into(),
        row_type_array_name: None.into(),
        object_id: [1; 16],
        catalog_oids: uqa_sql::catalog::relation_oids::RelationCatalogOids::legacy(
            uqa_sql::catalog::relation_oids::RelationOidKind::Table,
            &[1; 16],
        ),
        security: std::sync::Arc::new(crate::catalog::security::BoundTableSecurity::owner(
            uqa_sql::catalog::roles::RoleIdentity::BOOTSTRAP,
        ))
        .into(),
        columns: SharedTableDefinition::default(),
        columns_declared: true,
        checks: SharedTableDefinition::default(),
        foreign_keys: Vec::new().into(),
        keys: vec![current_key].into(),
        hierarchy: SharedTableDefinition::default(),
        persistence: uqa_sql::ast::RelationPersistence::Permanent,
    };
    rebind_current_key_names(
        candidate.key_constraints.iter_mut().chain(
            candidate
                .hierarchy
                .partition_inherited_key_constraints
                .iter_mut(),
        ),
        &current,
    );
    assert_eq!(
        candidate.key_constraints[0].name.as_deref(),
        Some("renamed")
    );
    assert_eq!(candidate.key_constraints[0].columns, ["new_column"]);
    assert_eq!(candidate.key_constraints[1], added);
    assert_eq!(
        candidate.hierarchy.partition_inherited_key_constraints[0]
            .name
            .as_deref(),
        Some("renamed")
    );
}
