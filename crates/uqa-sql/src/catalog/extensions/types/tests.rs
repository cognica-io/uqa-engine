//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::catalog::extensions::{
    ExtensionRegistryBuilder, PackageManifest, RegistryLimits, SQLExtension,
};
use uqa_core::catalog_identity::DatabaseId;

fn number(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).unwrap()
}

fn package() -> PackageManifest {
    let mut ext = SQLExtension::new("shapes", "v1", "");
    ext.types.push(TypeExport {
        id: TypeExportKey(number(41)),
        semantic_revision: "2".into(),
        domain: "closed interval".into(),
        formats: vec![
            TypeFormat {
                number: number(2),
                maximum_bytes: 16,
            },
            TypeFormat {
                number: number(1),
                maximum_bytes: 8,
            },
        ],
        writable: number(2),
        io: TypeIO {
            input: "parse".into(),
            output: "render".into(),
            receive: Some("read".into()),
            send: Some("write".into()),
        },
        limits: TypeLimits {
            memory_bytes: number(4096),
            text_bytes: 512,
            binary_bytes: Some(16),
        },
    });
    PackageManifest::new("test.shapes", "a", vec![ext])
}

#[test]
fn registration_binds_case_sensitive_symbols_in_their_package() {
    let first = package();
    let mut other = first.clone();
    other.key = "another.shapes".into();
    other.extensions[0].name = "more_shapes".into();
    let registry = ExtensionRegistryBuilder::default()
        .register(first)
        .unwrap()
        .register(other)
        .unwrap()
        .seal()
        .unwrap();
    for (key, name) in [("test.shapes", "shapes"), ("another.shapes", "more_shapes")] {
        for (symbol, op) in [
            ("parse", TypeFunction::Input),
            ("render", TypeFunction::Output),
            ("read", TypeFunction::Receive),
            ("write", TypeFunction::Send),
        ] {
            let (resolved, operation) = registry.type_symbol(key, symbol).unwrap();
            assert_eq!(operation, op);
            assert_eq!(resolved.extension.definition().name, name);
            assert_eq!(resolved.descriptor.id, TypeExportKey(number(41)));
        }
        assert!(registry.type_symbol(key, "PARSE").is_none());
    }
    assert!(registry.type_symbol("unknown", "parse").is_none());
    let ty = ExtensionTypeIdentity::new(DatabaseId::from_bytes([1; 16]), [2; 16]).unwrap();
    let export = registry
        .type_export("test.shapes", TypeExportKey(number(41)))
        .unwrap();
    assert_eq!(
        export
            .descriptor
            .layout(ty, number(1))
            .unwrap()
            .maximum_bytes,
        8
    );
    assert_eq!(
        export
            .descriptor
            .layout(ty, export.descriptor.writable)
            .unwrap()
            .maximum_bytes,
        16
    );
    assert!(export.descriptor.layout(ty, number(3)).is_none());
}

#[test]
fn canonical_order_and_semantic_revision_control_the_digest() {
    let mut manifest = package();
    let expected = manifest
        .clone()
        .canonical_digest(RegistryLimits::default())
        .unwrap();
    manifest.extensions[0].types[0].formats.reverse();
    let bytes = serde_json::to_vec_pretty(&manifest).unwrap();
    let registry = ExtensionRegistryBuilder::default()
        .register_json(&bytes, Some(expected))
        .unwrap()
        .seal()
        .unwrap();
    assert_eq!(registry.get("shapes").unwrap().package().digest, expected);
    manifest.extensions[0].types[0].semantic_revision.push('a');
    assert!(matches!(
        ExtensionRegistryBuilder::default().register_verified(manifest, Some(expected)),
        Err(PackageError::Digest(_))
    ));
}

#[test]
fn type_contract_rejects_ambiguous_packages_before_binding() {
    for change in [
        (|t: &mut TypeExport| t.formats.push(t.formats[0])) as fn(&mut TypeExport),
        |t| t.writable = number(5),
        |t| t.io.receive = Some(t.io.input.clone()),
        |t| t.io.output.clear(),
        |t| t.domain.push('\0'),
        |t| t.semantic_revision.clear(),
        |t| t.limits.binary_bytes = None,
        |t| {
            t.io.receive = None;
            t.io.send = None;
        },
    ] {
        let mut manifest = package();
        change(&mut manifest.extensions[0].types[0]);
        assert!(ExtensionRegistryBuilder::default()
            .register(manifest)
            .is_err());
    }
    let mut manifest = package();
    let mut second = manifest.extensions[0].clone();
    second.name = "additional".into();
    manifest.extensions.push(second);
    assert!(matches!(
        ExtensionRegistryBuilder::default().register(manifest.clone()),
        Err(PackageError::Duplicate("type export", _))
    ));
    manifest.extensions[1].types[0].id = TypeExportKey(number(42));
    assert!(matches!(
        ExtensionRegistryBuilder::default().register(manifest),
        Err(PackageError::Duplicate("package symbol", _))
    ));
}
