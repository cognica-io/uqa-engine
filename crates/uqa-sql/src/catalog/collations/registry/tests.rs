//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::catalog::collations::CollationLocale;
use uqa_core::{memory::MemoryBudget, CancellationToken};

fn named(schema: &str, name: &str) -> CollationChange {
    CollationChange::Defined(StoredCollation {
        identity: RelationIdentity::new(schema, name),
        owner: RoleIdentity::BOOTSTRAP,
        definition: CollationDefinition {
            locale: CollationLocale::ICU {
                locale: "und-u-ks-level2".into(),
                rules: Some("&z<a".into()),
            },
            deterministic: false,
            encoding: -1,
            version: Some("153.128".into()),
        },
    })
}

#[test]
fn installed_names_follow_their_oid_through_replacement_and_removal() {
    let mut catalog = CollationDefinitions::new();
    let control = ProductionControl::uncontrolled();
    let root = system_collation_named("und-x-icu").unwrap();
    let original = catalog.clone();
    let renamed = CollationChange::Defined(StoredCollation {
        identity: RelationIdentity::new("named_schema", "ci"),
        owner: RoleIdentity::BOOTSTRAP,
        definition: CollationDefinition {
            locale: CollationLocale::ICU {
                locale: "und".into(),
                rules: None,
            },
            deterministic: true,
            encoding: -1,
            version: root.definition.version.map(String::from),
        },
    });
    renamed.validate_durable_header(root.oid).unwrap();
    catalog.insert(root.oid, renamed).unwrap();
    assert!(catalog
        .collation_named("pg_catalog", root.name, &control)
        .unwrap()
        .is_none());
    let changed = catalog
        .collation_named("named_schema", "ci", &control)
        .unwrap()
        .unwrap();
    assert_eq!(changed.oid, root.oid);
    assert_eq!(catalog.collation(root.oid), Some(changed));
    assert_eq!(
        catalog
            .collations()
            .filter(|entry| entry.oid == root.oid)
            .count(),
        1
    );
    assert_eq!(changed.definition, root.definition);
    catalog.insert(root.oid, CollationChange::Removed).unwrap();
    assert!(catalog.collation(root.oid).is_none());
    assert!(!catalog.collations().any(|entry| entry.oid == root.oid));
    assert!(original
        .collation_named("pg_catalog", root.name, &control)
        .unwrap()
        .is_some());
}

#[test]
fn captured_declarations_preserve_removals_and_exclude_temporary_collations() {
    let mut catalog = CollationDefinitions::new();
    let root = system_collation_named("und-x-icu").unwrap();
    let declaration = named("public", "ci");
    catalog.insert(root.oid, CollationChange::Removed).unwrap();
    catalog.insert(40_000, declaration.clone()).unwrap();
    catalog
        .insert(40_001, named("pg_temp_4", "session_ci"))
        .unwrap();
    let budget = MemoryBudget::new(64 << 10);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let snapshot = catalog.capture(&control).unwrap();
    catalog.remove(&40_000).unwrap();
    assert_eq!(snapshot.len(), 2);
    assert_eq!(snapshot.get(&root.oid), Some(&CollationChange::Removed));
    assert_eq!(snapshot.get(&40_000), Some(&declaration));
    assert!(snapshot.get(&40_001).is_none());
    drop(snapshot);
    assert_eq!(budget.used(), 0);
}

fn catalog_image(
    catalog: &CollationDefinitions,
    control: &ProductionControl<'_>,
    token: &CancellationToken,
) -> Vec<u8> {
    let mut bytes = Vec::new();
    catalog
        .capture(control)
        .unwrap()
        .write_image(&mut bytes, token)
        .unwrap();
    bytes
}

#[test]
fn persistent_records_and_windowed_images_restore_the_same_collation_declarations() {
    let budget = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let root = system_collation_named("und-x-icu").unwrap();
    let mut source = CollationDefinitions::new();
    let mut records = CollationDefinitions::with_budget(&budget);
    for (oid, change) in [
        (root.oid, CollationChange::Removed),
        (40_000, named("public", "ci")),
    ] {
        let value = match &change {
            CollationChange::Removed => "null".into(),
            CollationChange::Defined(declaration) => serde_json::to_string(declaration).unwrap(),
        };
        records.read_stored(oid, &value, &control).unwrap();
        source.insert(oid, change).unwrap();
    }
    source
        .insert(40_001, named("pg_temp_4", "session_ci"))
        .unwrap();
    let bytes = catalog_image(&source, &control, &token);
    let mut input = CollationDefinitions::image_input(&budget, &budget, &token).unwrap();
    let mut reader = std::io::Cursor::new(&bytes);
    let restored = loop {
        let start = reader.position();
        let row = input
            .advance_with_window(
                &mut reader,
                1,
                uqa_core::image_io::ImageDecodeWindow { bytes: 7, steps: 3 },
            )
            .unwrap();
        assert!(reader.position() - start <= 7);
        if let Some(registry) = row {
            break registry;
        }
    };
    assert_eq!(records, restored);
    assert_eq!(catalog_image(&restored, &control, &token), bytes);
    assert!(restored.collation(root.oid).is_none());
    assert!(restored.collation(40_001).is_none());
    assert_eq!(
        restored.collation(40_000).unwrap().definition.locale,
        CollationLocale::ICU {
            locale: "und-u-ks-level2",
            rules: Some("&z<a")
        }
    );
    drop((input, records, restored));
    assert_eq!(budget.used(), 0);
}

#[test]
fn corrupt_collation_metadata_and_native_images_release_input_memory() {
    let token = CancellationToken::new();
    let budget = MemoryBudget::new(1 << 20);
    let control = ProductionControl::new(&budget, &token, &token);
    let CollationChange::Defined(mut corrupt) = named("public", "bad") else {
        unreachable!()
    };
    corrupt.definition.version = Some(format!("{}\0", "x".repeat(12_000)));
    for (oid, change) in [
        (40_000, CollationChange::Defined(corrupt)),
        (super::super::C_COLLATION_OID, CollationChange::Removed),
        (40_001, CollationChange::Removed),
        (1, named("public", "invalid_oid")),
    ] {
        let value = match &change {
            CollationChange::Defined(declaration) => serde_json::to_string(declaration).unwrap(),
            CollationChange::Removed => "null".into(),
        };
        let mut records = CollationDefinitions::with_budget(&budget);
        let error = records.read_stored(oid, &value, &control).unwrap_err();
        assert_eq!(error.sqlstate(), Some("XX001"));
        assert!(records.is_empty());
        let mut source = CollationDefinitions::new();
        source.insert(oid, change).unwrap();
        let bytes = catalog_image(&source, &control, &token);
        let error =
            CollationDefinitions::read_image(&mut bytes.as_slice(), &budget, &token).unwrap_err();
        assert_eq!(error.sqlstate(), Some("XX001"));
        assert_eq!(budget.used(), 0);
    }
}
