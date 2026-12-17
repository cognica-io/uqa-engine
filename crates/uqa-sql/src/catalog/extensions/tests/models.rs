//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Package identity includes the model's checked contract, never its host implementation.
use super::super::models::{
    AccessPathID, FieldDomain, ModelExport, ModelExportKey, ModelFormatID, OperationEffect,
    SectionKind,
};
use super::{package, seal, PackageManifest, TypeExportKey};
use std::num::NonZeroU32;

fn descriptor() -> ModelExport {
    let bigint = crate::catalog::type_metadata::pg_type_oid(&crate::ColumnType::BigInteger);
    let format = serde_json::json!({
        "id":1,
        "sections":[
            {"id":1,"kind":"entities","key_bytes":24,"value_bytes":16},
            {"id":2,"kind":"index","key_bytes":32,"value_bytes":24}
        ],
        "operations":[
            {"id":1,"name":"read","arguments":[{"name":"start","domain":{"builtin":bigint},"nullable":false}],
             "effect":{"scan":{"columns":[
                 {"name":"stamp","domain":{"builtin":bigint},"nullable":false},
                 {"name":"sequence","domain":{"builtin":bigint},"nullable":false}
             ],"default_path":1,"paths":[
                 {"id":1,"section":1,"required_arguments":[0],"ordering":[{"position":0,"descending":false,"nulls_first":false}]},
                 {"id":2,"section":2,"maximum_rows":1}
             ]}}},
            {"id":2,"name":"write","arguments":[],"effect":{"command":{"result":{"name":"affected","domain":{"builtin":bigint},"nullable":false}}}}
        ]
    });
    let mut other = format.clone();
    other["id"] = serde_json::json!(2);
    serde_json::from_value(serde_json::json!({
        "id":1,"name":"measurements","semantic_revision":"stable",
        "limits":{"configuration_bytes":256,"invocation_bytes":4096,"batch_rows":16,"batch_bytes":1024,"steps":256},
        "formats":[format,other],"default_format":1,"migrations":[{"from":1,"to":2}]
    })).unwrap()
}

fn model_package(model: ModelExport) -> PackageManifest {
    let mut manifest = package();
    manifest.extensions[0].models.push(model);
    manifest
}

fn digest(manifest: PackageManifest) -> [u8; 32] {
    let name = manifest.extensions[0].name.clone();
    seal(manifest).unwrap().get(&name).unwrap().package().digest
}

#[test]
fn registry_retains_typed_lookup_and_observable_column_order() {
    let id = NonZeroU32::MIN;
    let original = descriptor();
    let mut reordered = original.clone();
    reordered.formats.reverse();
    for format in &mut reordered.formats {
        format.sections.reverse();
        format.operations.reverse();
        let OperationEffect::Scan { paths, .. } = &mut format.operations[1].effect else {
            unreachable!()
        };
        paths.reverse();
    }
    let key = model_package(original.clone()).key;
    let registry = seal(model_package(reordered)).unwrap();
    let model = registry.model_export(&key, ModelExportKey(id)).unwrap();
    assert_eq!(model.descriptor, &original);
    assert_eq!(registry.model_exports().count(), 1);
    assert_eq!(model.extension.definition().name, "Pack.test");
    let current = model
        .descriptor
        .format(model.descriptor.default_format)
        .unwrap();
    assert!(current.resolve_operation("READ").is_none());
    assert_eq!(
        current.operation(current.operations[0].id),
        current.resolve_operation("read")
    );
    assert_eq!(
        current.section(current.sections[0].id).unwrap().kind,
        SectionKind::Entities
    );
    let edge = original.migrations[0];
    assert_eq!(model.descriptor.migration(edge.from, edge.to), Some(edge));
    assert_eq!(model.descriptor.migration(edge.to, edge.from), None);
    assert_eq!(
        model.extension.package().digest,
        digest(model_package(original.clone()))
    );
    let mut changed = original;
    let OperationEffect::Scan { columns, .. } = &mut changed.formats[0].operations[0].effect else {
        unreachable!()
    };
    columns.reverse();
    assert_ne!(
        model.extension.package().digest,
        digest(model_package(changed))
    );
    assert!(registry.model_export("other", ModelExportKey(id)).is_none());
    assert!(serde_json::to_value(package()).unwrap()["extensions"][0]
        .get("models")
        .is_none());
}

#[test]
fn invalid_contracts_are_rejected_before_exposure() {
    let mut model = descriptor();
    let absent = NonZeroU32::MAX;
    let invalid = |edit: fn(&mut ModelExport)| {
        let mut model = descriptor();
        edit(&mut model);
        assert!(seal(model_package(model)).is_err());
    };
    invalid(|m| m.formats.push(m.formats[0].clone()));
    invalid(|m| m.default_format = ModelFormatID(NonZeroU32::MAX));
    invalid(|m| m.migrations[0].to = m.migrations[0].from);
    invalid(|m| m.formats[0].sections[1].kind = SectionKind::Entities);
    invalid(|m| m.formats[0].sections[1].kind = SectionKind::Counter);
    invalid(|m| {
        m.formats[0].operations[1].documents = Some(super::super::models::DocumentProjection {
            population: "sensors".into(),
            mapping: "sensor_id".into(),
        });
    });
    invalid(|m| {
        m.formats[0].operations[0].documents = Some(super::super::models::DocumentProjection {
            population: "".into(),
            mapping: "sensor_id".into(),
        });
    });
    invalid(|m| m.formats[0].sections[1].value_bytes = NonZeroU32::MAX);
    invalid(|m| m.formats[0].operations[0].name = "write".into());
    invalid(|m| {
        m.formats[0].operations[0].arguments[0].domain =
            FieldDomain::Export(TypeExportKey(NonZeroU32::MIN));
    });
    invalid(|m| m.formats[0].operations[0].arguments[0].domain = FieldDomain::Builtin(0));
    invalid(|m| m.formats[0].sections.truncate(1));
    invalid(|m| m.formats[0].operations[0].arguments.clear());
    let OperationEffect::Scan { columns, .. } = &mut model.formats[0].operations[0].effect else {
        unreachable!()
    };
    columns.clear();
    assert!(seal(model_package(model.clone())).is_err());
    let mut model = descriptor();
    let OperationEffect::Scan { default_path, .. } = &mut model.formats[0].operations[0].effect
    else {
        unreachable!()
    };
    *default_path = AccessPathID(absent);
    assert!(seal(model_package(model)).is_err());
    let mut manifest = model_package(descriptor());
    manifest.extensions[0].models.push(descriptor());
    assert!(seal(manifest).is_err());
}

#[test]
fn packed_fields_keep_their_declared_dimensions_in_package_identity() {
    for (kind, expected) in [
        ("vector", crate::ColumnType::Vector(2)),
        ("tensor", crate::ColumnType::Tensor(2)),
    ] {
        let domain = serde_json::from_value::<FieldDomain>(serde_json::json!({(kind): 2})).unwrap();
        assert!(serde_json::from_value::<FieldDomain>(serde_json::json!({(kind): 0})).is_err());
        assert_eq!(*domain.builtin_type().unwrap(), expected);
        let mut model = descriptor();
        model.formats[0].operations[0].arguments[0].domain = domain;
        let manifest = model_package(model);
        let original = digest(manifest.clone());
        let mut other = manifest;
        other.extensions[0].models[0].formats[0].operations[0].arguments[0].domain =
            serde_json::from_value(serde_json::json!({(kind): 3})).unwrap();
        assert_ne!(original, digest(other));
    }
}
