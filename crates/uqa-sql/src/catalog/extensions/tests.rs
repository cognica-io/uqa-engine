//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18.4 fixture results and host package invariants.

use super::*;

mod models;

fn package() -> PackageManifest {
    let mut extension = SQLExtension::new("Pack.test", "A", "SELECT 'A'");
    extension.default_version = "beta".into();
    extension.control.comment = Some("Test package".into());
    extension.control.requires.push("plpgsql".into());
    extension.control.superuser = false;
    extension.control.relocatable = true;
    for version in ["Z", "beta", "a", "z", "next"] {
        extension.versions.push(ExtensionVersion {
            version: version.into(),
            install: (version == "Z").then(|| "SELECT 'Z'".into()),
            control: None,
        });
    }
    for (from, to) in [
        ("A", "beta"),
        ("Z", "beta"),
        ("beta", "Z"),
        ("A", "a"),
        ("A", "z"),
        ("z", "next"),
        ("a", "next"),
    ] {
        extension.updates.push(UpdateScript {
            from: from.into(),
            to: to.into(),
            sql: format!("SELECT '{from}--{to}'"),
        });
    }
    PackageManifest::new("org.example.pack", "first", vec![extension])
}

fn seal(package: PackageManifest) -> Result<ExtensionRegistry, PackageError> {
    ExtensionRegistryBuilder::default()
        .register(package)?
        .seal()
}

#[test]
fn postgres_installation_and_update_paths() {
    let registry = seal(package()).unwrap();
    let extension = registry.get("Pack.test").unwrap();
    assert!(registry.get("pack.test").is_none());
    let paths = |from, to: &str| {
        extension
            .scripts(from, to)
            .map(|scripts| scripts.into_iter().map(|step| step.to).collect::<Vec<_>>())
    };
    assert_eq!(paths(None, "beta"), Some(vec!["Z", "beta"]));
    assert_eq!(paths(Some("A"), "next"), Some(vec!["a", "next"]));
    assert_eq!(paths(Some("A"), "Z"), Some(vec!["beta", "Z"]));
    assert_eq!(paths(Some("beta"), "beta"), Some(vec![]));
    assert_eq!(paths(Some("Z"), "next"), None);
    assert_eq!(paths(None, "unknown"), None);
    assert_eq!(
        extension
            .available_versions()
            .map(|v| v.version)
            .collect::<Vec<_>>(),
        ["A", "Z", "a", "beta", "next", "z"]
    );
}

#[test]
fn canonical_digest_ignores_transport_order_and_pins_script_content() {
    let digest = seal(package())
        .unwrap()
        .get("Pack.test")
        .unwrap()
        .package()
        .digest;
    let mut reordered = package();
    reordered.extensions[0].updates.reverse();
    reordered.extensions[0].versions.reverse();
    let json = serde_json::to_vec_pretty(&serde_json::to_value(&reordered).unwrap()).unwrap();
    ExtensionRegistryBuilder::default()
        .register_json(&json, Some(digest))
        .unwrap()
        .seal()
        .unwrap();
    reordered.extensions[0].updates[0].sql.push(' ');
    assert!(matches!(
        ExtensionRegistryBuilder::default().register_verified(reordered, Some(digest)),
        Err(PackageError::Digest(_))
    ));
}

#[test]
fn validation_rejects_ambiguous_controls_graphs_and_unavailable_targets() {
    for invalidate in [
        |e: &mut SQLExtension| e.versions.push(e.versions[0].clone()),
        |e: &mut SQLExtension| e.updates.push(e.updates[0].clone()),
        |e: &mut SQLExtension| e.updates[0].to = "absent".into(),
        |e: &mut SQLExtension| e.control.schema = Some("public".into()),
        |e: &mut SQLExtension| e.control.requires.push("absent".into()),
        |e: &mut SQLExtension| e.control.requires.push(e.name.clone()),
        |e: &mut SQLExtension| e.default_version = "lost".into(),
        |e: &mut SQLExtension| e.name = "plpgsql".into(),
        |e: &mut SQLExtension| e.name = "escape/path".into(),
        |e: &mut SQLExtension| e.updates[0].sql.push('\0'),
        |e: &mut SQLExtension| e.versions.iter_mut().for_each(|v| v.install = None),
    ] {
        let mut package = package();
        invalidate(&mut package.extensions[0]);
        assert!(seal(package).is_err());
    }
}

#[test]
fn prerequisites_resolve_independently_of_registration_order_and_reject_cycles() {
    let mut first = package();
    first.extensions[0].control.requires.push("other".into());
    let mut second = PackageManifest::new(
        "org.example.second",
        "x",
        vec![SQLExtension::new("other", "v", "")],
    );
    let build = |second| {
        ExtensionRegistryBuilder::default()
            .register(first.clone())
            .unwrap()
            .register(second)
            .unwrap()
            .seal()
    };
    assert!(build(second.clone()).is_ok());
    second.dependencies.push(first.key.clone());
    assert!(matches!(build(second), Err(PackageError::Cycle("package"))));
}

#[test]
fn protocol_names_and_aggregate_bounds_are_enforced_before_publication() {
    for key in ["", "local", "org..local", BUNDLED_KEY, "org.한글"] {
        let mut package = package();
        package.key = key.into();
        assert!(seal(package).is_err());
    }
    let mut unknown = package();
    unknown.protocol += 1;
    assert!(matches!(seal(unknown), Err(PackageError::Protocol(_))));
    let tiny = RegistryLimits {
        bytes: 32,
        ..RegistryLimits::default()
    };
    assert!(matches!(
        ExtensionRegistryBuilder::with_limits(tiny).register(package()),
        Err(PackageError::Limit(_))
    ));
    let few = RegistryLimits {
        scripts: 1,
        ..RegistryLimits::default()
    };
    assert!(matches!(
        ExtensionRegistryBuilder::with_limits(few).register(package()),
        Err(PackageError::Limit(_))
    ));
    assert!(ExtensionRegistryBuilder::default()
        .register_json(br#"{"protocol":1,"protocol":1}"#, None)
        .is_err());
}
