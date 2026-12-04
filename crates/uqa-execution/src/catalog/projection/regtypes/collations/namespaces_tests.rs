//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Independent `PostgreSQL` namespace, ACL and missing-object diagnostics for both collation input forms.

use super::*;
use crate::catalog::{
    cache::RegtypeOutputCache, security::BoundSchemaSecurity, test_support::CatalogServices,
    CatalogReadView,
};
use uqa_sql::catalog::roles::RoleDefinition;
use uqa_sql::catalog::roles::RoleDefinitions;

#[derive(serde::Deserialize)]
struct Diagnostic {
    sqlstate: String,
    message: String,
    detail: Option<String>,
    hint: Option<String>,
}

#[derive(serde::Deserialize)]
struct Case {
    state: String,
    mode: String,
    name: String,
    oid: Option<i64>,
    error: Option<Diagnostic>,
}

fn catalog(revoked: bool) -> CatalogReadView {
    let mut snapshot = crate::catalog::test_support::empty_catalog()
        .snapshot()
        .clone();
    let mut reader = RoleDefinition::bootstrap();
    reader.name = "reader".into();
    reader.oid = 42;
    reader.object_id = [42; 16];
    reader.attributes.clear();
    snapshot.definitions.roles = uqa_core::memory::RetainedValue::new(
        RoleDefinitions::try_from_iter([
            ("uqa".into(), RoleDefinition::bootstrap()),
            ("reader".into(), reader),
        ])
        .unwrap(),
    );
    let mut schemas = std::collections::BTreeMap::from([
        (
            "public".into(),
            BoundSchemaSecurity::with_public_privileges(true),
        ),
        ("private".into(), BoundSchemaSecurity::bootstrap("private")),
    ]);
    if revoked {
        schemas.insert(
            "pg_catalog".into(),
            BoundSchemaSecurity::owner(uqa_sql::catalog::roles::RoleIdentity::BOOTSTRAP),
        );
    }
    snapshot.definitions.schemas = uqa_core::memory::RetainedValue::new(
        uqa_sql::catalog::security::schema_registry::SchemaRegistry::try_from_iter(schemas)
            .unwrap(),
    );
    CatalogReadView::new(snapshot)
}

#[test]
fn collation_namespace_selection_matches_postgresql_expression_and_regtype_rules() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../collations_namespaces.json")).unwrap();
    let mut failures = Vec::new();
    for case in cases {
        let catalog = catalog(case.state == "catalog_revoked");
        let mut services = CatalogServices::default();
        if !matches!(case.state.as_str(), "owner" | "temporary") {
            services.resolution.current_user = "reader".into();
        }
        match case.state.as_str() {
            "temporary" => services.resolution.temporary_namespace_allocated = true,
            "empty_path" => services.resolution.search_path.clear(),
            "private_path" => services.resolution.search_path = vec!["private".into()],
            _ => {}
        }
        let cache = RegtypeOutputCache::default();
        let context = services.context(&catalog, &cache);
        let observed = match case.mode.as_str() {
            "expression" => resolve_expression_collation_oid(&context, &case.name)
                .map(|oid| Some(i64::from(oid))),
            "regcollation" => resolve_regcollation_oid(&context, &case.name),
            "lookup" => lookup_regcollation_oid(&context, &case.name),
            _ => panic!("reference mode"),
        };
        let label = format!("{} {} {}", case.state, case.mode, case.name);
        match (observed, case.error) {
            (Ok(oid), None) if oid == case.oid => {}
            (Err(actual), Some(expected))
                if actual.sqlstate() == Some(expected.sqlstate.as_str())
                    && actual.to_string() == expected.message
                    && actual.detail() == expected.detail.as_deref()
                    && actual.hint() == expected.hint.as_deref() => {}
            (actual, _) => failures.push(format!("{label}: {actual:?}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn regcollation_input_and_output_agree_when_local_names_shadow_installed_collations() {
    use uqa_core::{catalog_role::RoleIdentity, memory::RetainedValue, RelationIdentity};
    use uqa_sql::catalog::collations::{
        registry::{CollationChange, CollationDefinitions, StoredCollation},
        CollationDefinition, CollationLocale,
    };

    let mut snapshot = catalog(false).snapshot().clone();
    let mut definitions = CollationDefinitions::new();
    for (oid, schema) in [(40_000, "public"), (40_001, "pg_temp_1")] {
        definitions
            .insert(
                oid,
                CollationChange::Defined(StoredCollation {
                    identity: RelationIdentity::new(schema, "C"),
                    owner: RoleIdentity::BOOTSTRAP,
                    definition: CollationDefinition {
                        locale: CollationLocale::Libc {
                            collate: "C".into(),
                            ctype: "C".into(),
                        },
                        deterministic: true,
                        encoding: -1,
                        version: None,
                    },
                }),
            )
            .unwrap();
    }
    snapshot.definitions.collation_definitions = RetainedValue::new(definitions);
    let catalog = CatalogReadView::new(snapshot);
    let mut services = CatalogServices::default();
    services.resolution.temporary_namespace_allocated = true;
    services.resolution.search_path = vec!["public".into(), "pg_catalog".into()];
    let cache = RegtypeOutputCache::default();
    let context = services.context(&catalog, &cache);
    let definitions = &catalog.snapshot().definitions.collation_definitions;
    let visibility = OutputVisibility::from_resolution(&catalog, &services.resolution);
    for (oid, spelling) in [
        (950, r#"pg_catalog."C""#),
        (40_000, r#""C""#),
        (40_001, r#"pg_temp_1."C""#),
    ] {
        assert_eq!(
            format_regcollation(definitions, &visibility, oid).as_deref(),
            Some(spelling)
        );
        assert_eq!(
            resolve_regcollation_oid(&context, spelling).unwrap(),
            Some(oid)
        );
        assert_eq!(
            resolve_expression_collation_oid(&context, spelling)
                .map(i64::from)
                .unwrap(),
            oid
        );
    }
}
