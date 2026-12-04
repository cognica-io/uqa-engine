//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use serde::Deserialize;
use uqa_core::{image_io::ImageDecodeWindow, memory::MemoryBudget, CancellationToken};

#[derive(Deserialize)]
struct Snapshot {
    name: String,
    rows: Vec<[u32; 5]>,
    routines: Vec<[String; 7]>,
}

#[derive(Deserialize)]
struct Reference {
    snapshots: Vec<Snapshot>,
}

fn reference() -> Vec<Snapshot> {
    serde_json::from_str::<Reference>(include_str!(
        "../../../../../tests/parity/pg18/registered_transform_catalog_rows.json"
    ))
    .unwrap()
    .snapshots
}

fn assert_catalog(registry: &Transforms, snapshot: &Snapshot) {
    assert!(
        registry
            .iter()
            .map(|(key, row)| row.catalog_oids(*key))
            .eq(snapshot.rows.iter().copied()),
        "{}",
        snapshot.name
    );
}

fn bound(snapshot: &Snapshot, key: TransformKey) -> BoundTransform {
    let (mut from_sql, mut to_sql) = (0, 0);
    for [oid, name, result, args, volatility, kind, returns_set] in &snapshot.routines {
        let args = args
            .split_whitespace()
            .map(|arg| arg.parse().unwrap())
            .collect::<Vec<_>>();
        let (direction, selected) = match name.as_str() {
            "jsonb_to_plpython3" => (TransformDirection::FromSQL, &mut from_sql),
            "plpython3_to_jsonb" => (TransformDirection::ToSQL, &mut to_sql),
            name => panic!("unexpected JSONB transform routine {name}"),
        };
        TransformFunction {
            return_type: result.parse().unwrap(),
            argument_types: &args,
            volatile: volatility == "v",
            normal: kind == "f",
            returns_set: returns_set == "t",
        }
        .validate(direction, key.type_oid)
        .unwrap();
        *selected = oid.parse().unwrap();
    }
    BoundTransform {
        key,
        routines: TransformRoutines::from_oids(from_sql, to_sql).unwrap(),
        temporary: false,
    }
}

#[test]
fn one_direction_transforms_preserve_the_serialized_routine_tags() {
    for (from, to, encoded) in [(7, 0, r#"{"FromSql":7}"#), (0, 11, r#"{"ToSql":11}"#)] {
        let routines = TransformRoutines::from_oids(from, to).unwrap();
        assert_eq!(serde_json::to_string(&routines).unwrap(), encoded);
        assert_eq!(
            serde_json::from_str::<TransformRoutines>(encoded).unwrap(),
            routines
        );
    }
}

#[test]
fn registered_jsonb_transform_preserves_identity_and_replaces_both_directions() {
    let snapshots = reference();
    let mut registry = Transforms::new();
    let [oid, ty, lang, from_sql, to_sql] = snapshots[1].rows[0];
    let key = TransformKey::new(ty, lang).unwrap();
    assert_catalog(&registry, &snapshots[0]);
    let row = registry
        .define(
            bound(&snapshots[1], key),
            false,
            "jsonb",
            "plpython3u",
            || Ok(oid),
        )
        .unwrap();
    assert_catalog(&registry, &snapshots[1]);
    assert!(row.references(key).eq([
        ObjectAddress::whole(TYPE_CLASS, ty),
        ObjectAddress::whole(LANGUAGE_CLASS, lang),
        ObjectAddress::whole(PROCEDURE_CLASS, from_sql),
        ObjectAddress::whole(PROCEDURE_CLASS, to_sql),
    ]));
    let duplicate = registry
        .define(
            bound(&snapshots[2], key),
            false,
            "jsonb",
            "plpython3u",
            || panic!("duplicate allocated an OID"),
        )
        .unwrap_err();
    assert_eq!(duplicate.sqlstate(), Some("42710"));
    assert_catalog(&registry, &snapshots[1]);
    let original = registry.clone();
    for snapshot in &snapshots[2..=3] {
        registry
            .define(bound(snapshot, key), true, "jsonb", "plpython3u", || {
                panic!("replacement allocated an OID")
            })
            .unwrap();
        assert_catalog(&registry, snapshot);
        assert_eq!(registry.get(&key).unwrap().references(key).count(), 3);
    }
    let before_drop = registry.clone();
    assert!(registry.remove(&key).unwrap());
    assert_catalog(&registry, &snapshots[4]);
    assert_catalog(&before_drop, &snapshots[5]);
    assert_catalog(&registry, &snapshots[6]);
    assert_catalog(&original, &snapshots[1]);
}

fn wire(rows: &[[u32; 5]]) -> Vec<u8> {
    let mut bytes = b"UQATRF01".to_vec();
    bytes.extend(u64::try_from(rows.len()).unwrap().to_le_bytes());
    for fields in rows {
        for field in fields {
            bytes.extend(field.to_le_bytes());
        }
    }
    bytes
}

#[test]
fn transform_image_preserves_native_ids_and_missing_directions_in_single_byte_windows() {
    let token = CancellationToken::new();
    let input = MemoryBudget::new(1 << 20);
    let mutations = MemoryBudget::new(1 << 20);
    for snapshot in reference() {
        let bytes = wire(&snapshot.rows);
        let mut reader = bytes.as_slice();
        let mut decoder = Transforms::image_input(&input, &mutations, &token).unwrap();
        let registry = loop {
            let before = reader.len();
            let result = decoder
                .advance_with_window(&mut reader, 1, ImageDecodeWindow { bytes: 1, steps: 1 })
                .unwrap();
            assert!(before - reader.len() <= 1);
            if let Some(registry) = result {
                break registry;
            }
        };
        assert!(reader.is_empty());
        assert!(registry.budget().shares_allowance(&mutations));
        assert_catalog(&registry, &snapshot);
        let captured = registry
            .capture(&ProductionControl::new(&mutations, &token, &token))
            .unwrap();
        let mut encoded = Vec::new();
        captured.write_image(&mut encoded, &token).unwrap();
        assert_eq!(encoded, bytes);
    }
    assert_eq!(input.used(), 0);
    assert_eq!(mutations.used(), 0);
}

#[test]
fn transform_image_rejects_invalid_identities_and_partial_or_repeated_rows() {
    let token = CancellationToken::new();
    let memory = MemoryBudget::new(1 << 20);
    let [oid, ty, lang, from_sql, to_sql] = reference()[1].rows[0];
    let row = [oid, ty, lang, from_sql, to_sql];
    let complete = wire(&[row]);
    let read_error = |mut bytes: &[u8]| {
        let Err(error) = Transforms::read_image(&mut bytes, &memory, &token) else {
            panic!("accepted a malformed transform image");
        };
        assert_eq!(memory.used(), 0);
        error
    };
    for end in 0..complete.len() {
        let SQLError::Host(source) = read_error(&complete[..end]) else {
            panic!("expected a truncated source at byte {end}");
        };
        assert_eq!(
            source.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
    }
    let reject = |bytes: &[u8]| assert_eq!(read_error(bytes).sqlstate(), Some("XX001"));
    let mut trailing = complete;
    trailing.push(0);
    reject(&trailing);
    for column in 0..3 {
        let mut invalid = row;
        invalid[column] = 0;
        reject(&wire(&[invalid]));
    }
    reject(&wire(&[[oid, ty, lang, 0, 0]]));
    reject(&wire(&[row, [oid + 1, ty, lang, from_sql, to_sql]]));
    reject(&wire(&[row, [oid, ty + 1, lang, from_sql, to_sql]]));
    reject(&wire(&[row, [oid + 1, ty - 1, lang, from_sql, to_sql]]));
}
