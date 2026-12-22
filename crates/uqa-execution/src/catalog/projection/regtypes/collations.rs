//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Collation namespace selection and the OID-input and soft-error boundaries of `regcollation`.

use super::{parse_dash_or_oid, CatalogContext, OutputVisibility, SQLError};
use uqa_sql::catalog::collations::registry::CollationDefinitions;
mod production;
pub use production::resolve_expression_collation_oid_with_control;

/// `regcollationin`: numeric OIDs pass through; names identify a collation available for UTF8.
pub fn resolve_regcollation_oid(
    context: &CatalogContext<'_>,
    input: &str,
) -> Result<Option<i64>, SQLError> {
    if let Some(oid) = parse_dash_or_oid(input)? {
        return Ok(Some(oid));
    }
    resolve_named_collation(context, input, true).map(Some)
}

/// A COLLATE name must identify an existing namespace and collation; numeric OID input and soft missing-schema lookup belong only to `regcollation`.
pub fn resolve_expression_collation_oid(
    context: &CatalogContext<'_>,
    input: &str,
) -> Result<u32, SQLError> {
    resolve_expression_collation_oid_with_control(
        context,
        input,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
}

pub(super) fn resolve_regcollation_name_with_control(
    context: &CatalogContext<'_>,
    input: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<i64, SQLError> {
    production::resolve_named_collation(context, input, true, control)
}

fn resolve_named_collation(
    context: &CatalogContext<'_>,
    input: &str,
    missing_schema_ok: bool,
) -> Result<i64, SQLError> {
    production::resolve_named_collation(
        context,
        input,
        missing_schema_ok,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
}

pub(super) fn lookup_regcollation_oid(
    context: &CatalogContext<'_>,
    input: &str,
) -> Result<Option<i64>, SQLError> {
    match resolve_regcollation_oid(context, input) {
        Err(SQLError::Routine { sqlstate, .. })
            if matches!(sqlstate.as_str(), "22P02" | "22003" | "42602" | "42704") =>
        {
            Ok(None)
        }
        result => result,
    }
}

pub(super) fn format_regcollation(
    definitions: &CollationDefinitions,
    visibility: &OutputVisibility,
    oid: i64,
) -> Option<String> {
    let entry = definitions.collation(u32::try_from(oid).ok()?)?;
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    let visible = super::input::namespaced::object_search_path(
        &visibility.schemas,
        &visibility.temporary_schema,
    )
    .find_map(|schema| {
        definitions
            .collation_named(schema, entry.name, &control)
            .expect("an uncontrolled name lookup cannot be cancelled")
    });
    Some(if visible.is_some_and(|first| first.oid == entry.oid) {
        uqa_sql::expr::quote_ident(entry.name)
    } else {
        super::qualified_name(entry.schema, entry.name)
    })
}

/// Reconstruct a selected collation using only namespace visibility, without building unrelated type metadata.
pub(in crate::catalog::projection) fn collation_name_for_address(
    context: &CatalogContext<'_>,
    definitions: &CollationDefinitions,
    oid: u32,
) -> Result<Option<String>, SQLError> {
    Ok(format_regcollation(
        definitions,
        &OutputVisibility::from_context(context)?,
        i64::from(oid),
    ))
}

/// Reconstruct a collation clause from the same catalog snapshot used to bind its stored expression.
pub(crate) fn format_expression_collation(
    catalog: &crate::catalog::CatalogReadView,
    resolution: &crate::catalog::RelationNameResolution,
    oid: u32,
) -> Option<String> {
    format_regcollation(
        &catalog.snapshot().definitions.collation_definitions,
        &OutputVisibility::from_resolution(catalog, resolution),
        i64::from(oid),
    )
}

/// Render the selected collation for an index or partition key.
pub(crate) fn append_key_collation(
    key: &mut String,
    catalog: &crate::catalog::CatalogReadView,
    resolution: &crate::catalog::RelationNameResolution,
    oid: u32,
) -> Result<(), uqa_sql::SQLError> {
    let name = format_expression_collation(catalog, resolution, oid)
        .ok_or_else(|| uqa_sql::catalog::collations::missing_error(oid))?;
    key.push_str(" COLLATE ");
    key.push_str(&name);
    Ok(())
}

#[cfg(test)]
mod namespaces_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collation_output_matches_independent_postgresql_names() {
        let reference: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/parity/pg18/regcollation_oracle.expected.json"
        )))
        .unwrap();
        let case = reference["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|case| case["id"] == "known_oids")
            .unwrap();
        let visibility = OutputVisibility {
            temporary_schema: String::new(),
            schemas: vec!["pg_catalog".into(), "public".into()],
        };
        let catalog = CollationDefinitions::new();
        for (oid, expected) in [950, 951, 100, 811, 962, 963, 6411]
            .into_iter()
            .zip(case["results"][0]["rows"][0].as_array().unwrap())
        {
            assert_eq!(
                format_regcollation(&catalog, &visibility, oid).as_deref(),
                expected.as_str()
            );
        }
        assert_eq!(format_regcollation(&catalog, &visibility, 0), None);
        assert_eq!(format_regcollation(&catalog, &visibility, 123_456), None);
    }
}
