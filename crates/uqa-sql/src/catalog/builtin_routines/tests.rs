//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::collections::BTreeSet;

use super::PG18_BUILTIN_ROUTINE_GROUPS;

mod call_signatures;
mod range_subtype_distance;

#[test]
fn sequence_calls_keep_the_selected_procedure_identity() {
    use super::{SequenceFunction, NEXTVAL};
    use crate::ast::FunctionBinding;
    let mut binding = FunctionBinding::builtin_with_oid(
        "other.label",
        Some(NEXTVAL.identity().nonzero_oid()),
        None,
    );
    assert_eq!(
        SequenceFunction::for_call("other.label", Some(&binding)),
        Some(SequenceFunction::Next)
    );
    let lower = super::bootstrap_routines_named("lower").first().unwrap();
    binding.builtin_oid = Some(lower.identity().nonzero_oid());
    assert!(!SequenceFunction::references_sequence(
        "nextval",
        Some(&binding)
    ));
    binding.builtin_oid = None;
    binding.name = "pg_catalog.nextval".into();
    assert!(SequenceFunction::references_sequence(
        "legacy_label",
        Some(&binding)
    ));
    binding.builtin = false;
    binding.object_id = Some([42; 16]);
    assert!(!SequenceFunction::references_sequence(
        "nextval",
        Some(&binding)
    ));
    assert_eq!(
        SequenceFunction::lookup("PG_CATALOG.SETVAL"),
        Some(SequenceFunction::Set)
    );
    assert_eq!(SequenceFunction::lookup("user_schema.setval"), None);
}

#[test]
fn type_io_catalog_identities_match_postgresql() {
    let reference: serde_json::Value =
        serde_json::from_str(include_str!("tests/type_io.json")).unwrap();
    for expected in reference["routines"].as_array().unwrap() {
        let routine = PG18_BUILTIN_ROUTINE_GROUPS
            .iter()
            .flat_map(|group| group.iter())
            .find(|entry| Some(entry.oid) == expected["oid"].as_i64())
            .unwrap();
        assert_eq!(
            serde_json::json!({
                "oid": routine.oid,
                "proname": routine.name,
                "prokind": routine.kind,
                "proisstrict": routine.strict,
                "provolatile": routine.volatility,
                "proparallel": routine.parallel,
                "proleakproof": routine.leakproof,
                "prorettype": routine.return_type,
                "args": routine.argument_types,
                "prosrc": routine.source,
            }),
            *expected
        );
    }
}

#[test]
fn type_introspection_metadata_matches_postgresql() {
    let reference: serde_json::Value =
        serde_json::from_str(include_str!("tests/type_introspection.json")).unwrap();
    let expected = &reference["cases"][0]["results"][0]["rows"][0];
    let oid = expected[0].as_str().unwrap().parse::<i64>().unwrap();
    let routine = PG18_BUILTIN_ROUTINE_GROUPS
        .iter()
        .flat_map(|group| group.iter())
        .find(|routine| routine.oid == oid)
        .unwrap();
    assert!(routine.argument_names.is_empty());
    assert_eq!(
        serde_json::json!([
            routine.oid.to_string(),
            routine.name,
            routine.kind,
            boolean_text(routine.strict),
            routine.volatility,
            routine.parallel,
            boolean_text(routine.leakproof),
            routine.return_type.to_string(),
            routine
                .argument_types
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(" "),
            null,
            routine.default_arguments.to_string(),
            routine.argument_defaults,
            routine.source,
            routine.language().to_string(),
        ]),
        *expected,
    );
}

#[test]
fn integer_series_metadata_matches_postgresql() {
    let reference: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/parity/pg18/series_binding_oracle.expected.json"
    )))
    .unwrap();
    let catalog = &reference["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["id"] == "catalog")
        .unwrap()["results"][0];
    let expected = catalog["rows"].as_array().unwrap();
    assert_eq!(expected.len(), 6);
    for row in expected {
        let oid = row[0].as_str().unwrap().parse::<i64>().unwrap();
        let routine = PG18_BUILTIN_ROUTINE_GROUPS
            .iter()
            .flat_map(|group| group.iter())
            .find(|routine| routine.oid == oid)
            .unwrap();
        let actual = vec![
            routine.oid.to_string(),
            routine.name.into(),
            routine.source.into(),
            routine.kind.into(),
            boolean_text(routine.strict).into(),
            routine.volatility.into(),
            routine.parallel.into(),
            boolean_text(routine.leakproof).into(),
            boolean_text(routine.returns_set()).into(),
            routine.estimated_rows().to_string(),
            routine.argument_types.len().to_string(),
            routine.default_arguments.to_string(),
            routine.support_oid().to_string(),
            routine
                .argument_types
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(" "),
            routine.return_type.to_string(),
        ];
        assert_eq!(serde_json::to_value(actual).unwrap(), *row, "OID {oid}");
    }
}

#[test]
fn clock_and_case_metadata_matches_postgresql() {
    assert_catalog_metadata(
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/parity/pg18/builtin_routine_identities_oracle.expected.json"
        )),
        7,
    );
}

#[test]
fn numeric_metadata_matches_postgresql() {
    assert_catalog_metadata(
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/parity/pg18/numeric_routine_identities_oracle.expected.json"
        )),
        11,
    );
}

#[test]
fn temporal_metadata_matches_postgresql() {
    assert_catalog_metadata(
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/parity/pg18/date_trunc_timezone_oracle.expected.json"
        )),
        7,
    );
}

#[test]
fn timestamp_zone_metadata_matches_postgresql() {
    let expected: Vec<Vec<String>> = serde_json::from_str(include_str!("timezone.json")).unwrap();
    assert_eq!(expected.len(), 6);
    for row in expected {
        let oid = row[0].parse::<i64>().unwrap();
        let routine = PG18_BUILTIN_ROUTINE_GROUPS
            .iter()
            .flat_map(|group| group.iter())
            .find(|routine| routine.oid == oid)
            .unwrap();
        assert_eq!(
            vec![
                routine.oid.to_string(),
                routine.name.into(),
                routine.source.into(),
                routine.volatility.into(),
                routine.strict.to_string(),
                routine.parallel.into(),
                routine.return_type.to_string(),
                routine
                    .argument_types
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(" "),
            ],
            row
        );
    }
}

#[test]
fn extraction_metadata_and_sql_wrapper_match_postgresql() {
    let reference: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/parity/pg18/finite_extraction_oracle.expected.json"
    )))
    .unwrap();
    let cases = reference["cases"].as_array().unwrap();
    let catalog = &cases.iter().find(|case| case["id"] == "catalog").unwrap()["results"][0];
    let columns = catalog["columns"].as_array().unwrap();
    let rows = catalog["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 12);
    for row in rows {
        let oid = row[0].as_str().unwrap().parse::<i64>().unwrap();
        let entry = PG18_BUILTIN_ROUTINE_GROUPS
            .iter()
            .flat_map(|group| group.iter())
            .find(|entry| entry.oid == oid)
            .unwrap();
        let actual = serde_json::json!({
            "oid": entry.oid.to_string(),
            "proname": entry.name,
            "argument_oids": entry.argument_types.iter().map(i64::to_string).collect::<Vec<_>>().join(" "),
            "prorettype": entry.return_type.to_string(),
            "prolang": entry.language().to_string(),
            "lanname": crate::catalog::languages::language_name(u32::try_from(entry.language()).unwrap()),
            "prosrc": entry.source,
            "provolatile": entry.volatility,
            "proisstrict": boolean_text(entry.strict),
            "proretset": boolean_text(entry.returns_set()),
            "proparallel": entry.parallel,
            "proleakproof": boolean_text(entry.leakproof),
            "procost": "1",
            "prorows": entry.estimated_rows().to_string(),
            "pronargdefaults": entry.default_arguments.to_string(),
            "proargdefaults": entry.argument_defaults,
            "proargnames": if entry.argument_names.is_empty() { None } else { Some(entry.argument_names) },
            "prosupport": "0",
            "provariadic": entry.variadic_type().to_string(),
            "prokind": entry.kind,
            "has_sql_body": boolean_text(entry.sql_body().is_some()),
        });
        for (column, expected) in columns.iter().zip(row.as_array().unwrap()) {
            let column = column.as_str().unwrap();
            assert_eq!(&actual[column], expected, "OID {oid} {column}");
        }
        if oid == 1384 {
            let body = &cases
                .iter()
                .find(|case| case["id"] == "date_wrapper")
                .unwrap()["results"][0]["rows"][0][0];
            assert_eq!(entry.sql_body().as_deref(), body.as_str());
        }
    }
}

#[test]
fn substring_metadata_and_sql_body_match_postgresql() {
    let transcript = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/parity/pg18/substring_pattern_forms_oracle.expected.json"
    ));
    assert_catalog_metadata(transcript, 10);
    let reference: serde_json::Value = serde_json::from_str(transcript).unwrap();
    let rows = |id: &str| {
        reference["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|case| case["id"] == id)
            .unwrap()["results"][0]["rows"]
            .clone()
    };
    let entry = |oid: i64| {
        PG18_BUILTIN_ROUTINE_GROUPS
            .iter()
            .flat_map(|group| group.iter())
            .find(|entry| entry.oid == oid)
            .copied()
            .unwrap()
    };
    assert_eq!(
        entry(2074).sql_body().as_deref(),
        rows("catalog_body")[0][0].as_str()
    );
    let languages = rows("catalog_languages");
    for (row, oid) in languages.as_array().unwrap().iter().zip([2073, 2074]) {
        let routine = entry(oid);
        assert_eq!(row[0], serde_json::json!(oid.to_string()));
        assert_eq!(
            row[1],
            serde_json::json!(crate::catalog::languages::language_name(
                u32::try_from(routine.language()).unwrap()
            ))
        );
        assert_eq!(
            row[2],
            serde_json::json!(boolean_text(routine.sql_body().is_some()))
        );
    }
}

#[test]
fn regexp_matches_metadata_and_set_estimates_match_postgresql() {
    assert_set_returning_metadata(
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/parity/pg18/regexp_matches_rows_oracle.expected.json"
        )),
        2,
    );
}

#[test]
fn regexp_split_metadata_and_set_estimates_match_postgresql() {
    assert_set_returning_metadata(
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/parity/pg18/regexp_split_functions_oracle.expected.json"
        )),
        4,
    );
}

#[test]
fn regular_expression_identities_match_postgresql_and_the_sql_signatures() {
    let transcript = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/parity/pg18/regular_expression_identities_oracle.expected.json"
    ));
    assert_catalog_metadata(transcript, 29);
    let reference: serde_json::Value = serde_json::from_str(transcript).unwrap();
    let arguments = &reference["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["id"] == "catalog_arguments")
        .unwrap()["results"][0];
    let rows = arguments["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 29);
    for row in rows {
        let oid = row[0].as_str().unwrap().parse::<i64>().unwrap();
        let routine = PG18_BUILTIN_ROUTINE_GROUPS
            .iter()
            .flat_map(|group| group.iter())
            .find(|routine| routine.oid == oid)
            .unwrap();
        let actual = serde_json::json!([
            routine.oid.to_string(),
            routine.argument_types.len().to_string(),
            routine.default_arguments.to_string(),
            boolean_text(routine.argument_defaults.is_none()),
            format!("{{{}}}", routine.argument_names.join(",")),
            boolean_text(routine.argument_modes().is_none()),
            boolean_text(routine.all_argument_types().is_none()),
            routine.variadic_type().to_string(),
            boolean_text(routine.returns_set()),
            routine.estimated_rows().to_string(),
            "1",
            routine.support_oid().to_string(),
            routine.language().to_string(),
            "f",
            "t",
        ]);
        assert_eq!(&actual, row, "OID {oid}");
        assert_selects_sql_signature(routine);
    }
}

/// Positional and fully named calls select the SQL owner's declaration with this routine's argument and result types.
fn assert_selects_sql_signature(routine: &super::BuiltinRoutineCatalogEntry) {
    let argument_types = routine
        .argument_types
        .iter()
        .map(|oid| {
            crate::catalog::type_metadata::builtin_scalar_type(u32::try_from(*oid).unwrap())
                .cloned()
        })
        .collect::<Vec<_>>();
    let positional = vec![None; argument_types.len()];
    let named = routine
        .argument_names
        .iter()
        .map(|name| Some((*name).to_owned()))
        .collect::<Vec<_>>();
    for names in [positional, named] {
        let selected = crate::type_resolution::resolve_fixed_builtin_call(
            routine.name,
            None,
            &names,
            &argument_types,
            false,
            None,
        )
        .unwrap()
        .unwrap()
        .selected;
        assert_eq!(
            selected.binding.name.as_ref(),
            format!("pg_catalog.{}", routine.name)
        );
        assert_eq!(
            selected
                .binding
                .argument_types
                .iter()
                .map(|name| crate::catalog::type_metadata::routine_type_oid(name))
                .collect::<Vec<_>>(),
            routine.argument_types,
            "OID {}",
            routine.oid
        );
        assert_eq!(
            crate::catalog::type_metadata::pg_type_oid(&selected.return_type),
            routine.return_type,
            "OID {}",
            routine.oid
        );
    }
}

/// Compare the `catalog` case's identities and the `catalog_set_metadata` case's `proretset`, `prorows` and `proargnames` with the routine catalog.
fn assert_set_returning_metadata(transcript: &str, expected_count: usize) {
    assert_catalog_metadata(transcript, expected_count);
    let reference: serde_json::Value = serde_json::from_str(transcript).unwrap();
    let rows = reference["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["id"] == "catalog_set_metadata")
        .unwrap()["results"][0]["rows"]
        .clone();
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), expected_count);
    for row in rows {
        let oid = row[0].as_str().unwrap().parse::<i64>().unwrap();
        let routine = PG18_BUILTIN_ROUTINE_GROUPS
            .iter()
            .flat_map(|group| group.iter())
            .find(|routine| routine.oid == oid)
            .unwrap();
        assert_eq!(
            [
                boolean_text(routine.returns_set()).to_string(),
                routine.estimated_rows().to_string(),
                format!("{{{}}}", routine.argument_names.join(",")),
            ],
            [
                row[1].as_str().unwrap(),
                row[2].as_str().unwrap(),
                row[3].as_str().unwrap()
            ],
            "OID {oid}"
        );
    }
}

fn assert_catalog_metadata(transcript: &str, expected_count: usize) {
    let reference: serde_json::Value = serde_json::from_str(transcript).unwrap();
    let catalog = reference["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["id"] == "catalog")
        .unwrap();
    let expected: Vec<Vec<String>> =
        serde_json::from_value(catalog["results"][0]["rows"].clone()).unwrap();
    assert_eq!(expected.len(), expected_count);
    let oids: BTreeSet<i64> = expected.iter().map(|row| row[0].parse().unwrap()).collect();
    let mut routines: Vec<_> = PG18_BUILTIN_ROUTINE_GROUPS
        .iter()
        .flat_map(|group| group.iter())
        .filter(|routine| oids.contains(&routine.oid))
        .collect();
    routines.sort_by_key(|routine| routine.oid);
    let actual: Vec<Vec<String>> = routines
        .into_iter()
        .map(|routine| {
            vec![
                routine.oid.to_string(),
                routine.name.into(),
                routine.kind.into(),
                boolean_text(routine.strict).into(),
                routine.volatility.into(),
                routine.parallel.into(),
                boolean_text(routine.leakproof).into(),
                routine.return_type.to_string(),
                routine
                    .argument_types
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(" "),
                routine.source.into(),
            ]
        })
        .collect();
    assert_eq!(actual, expected);
}

fn boolean_text(value: bool) -> &'static str {
    if value {
        "t"
    } else {
        "f"
    }
}

#[test]
fn builtin_routine_oids_and_signatures_are_unique() {
    let mut oids = BTreeSet::new();
    let mut signatures = BTreeSet::new();
    for routine in PG18_BUILTIN_ROUTINE_GROUPS
        .iter()
        .flat_map(|group| group.iter())
    {
        assert!(
            oids.insert(routine.oid),
            "duplicate OID {} for {}",
            routine.oid,
            routine.name
        );
        assert!(
            signatures.insert((routine.name, routine.argument_types)),
            "duplicate signature {}({:?})",
            routine.name,
            routine.argument_types
        );
    }
}

#[test]
fn array_inspection_metadata_matches_postgresql() {
    assert_catalog_metadata(
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/parity/pg18/array_inspection_routine_identities_oracle.expected.json"
        )),
        6,
    );
}

#[test]
fn regcollation_lookup_metadata_matches_postgresql() {
    let reference: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/parity/pg18/regcollation_oracle.expected.json"
    )))
    .unwrap();
    let case = reference["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["id"] == "lookup_metadata")
        .unwrap();
    let entry = PG18_BUILTIN_ROUTINE_GROUPS
        .iter()
        .flat_map(|group| group.iter())
        .find(|entry| entry.oid == 4195)
        .unwrap();
    let actual = vec![
        entry.oid.to_string(),
        entry.name.into(),
        entry.return_type.to_string(),
        entry
            .argument_types
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(" "),
        boolean_text(entry.strict).into(),
        entry.volatility.into(),
        entry.parallel.into(),
    ];
    assert_eq!(
        serde_json::to_value(actual).unwrap(),
        case["results"][0]["rows"][0]
    );
}

#[test]
fn output_calls_follow_the_procedure_and_respect_user_overloads() {
    use super::{JSONOutput, Quoting, ValueOutput};
    use crate::ast::FunctionBinding;
    let mut binding = FunctionBinding::builtin_with_oid("other.label", None, None);
    for (name, expected) in [
        ("quote_literal", ValueOutput::Quote(Quoting::Literal)),
        ("quote_nullable", ValueOutput::Quote(Quoting::Nullable)),
        ("quote_ident", ValueOutput::Quote(Quoting::Identifier)),
        ("array_to_string", ValueOutput::ArrayToString),
        ("array_to_json", ValueOutput::JSON(JSONOutput::Array)),
        ("row_to_json", ValueOutput::JSON(JSONOutput::Record)),
        (
            "to_jsonb",
            ValueOutput::JSON(JSONOutput::Scalar { binary: true }),
        ),
    ] {
        let entries = super::bootstrap_routines_named(name);
        assert!(!entries.is_empty());
        for entry in entries {
            binding.builtin_oid = Some(entry.identity().nonzero_oid());
            assert_eq!(
                ValueOutput::for_call("other.label", Some(&binding)),
                Some(expected)
            );
            let actual = ValueOutput::for_signature(
                "other.label",
                Some(&binding),
                entry.argument_types.len(),
            )
            .unwrap();
            assert_eq!(actual.oid, entry.oid);
        }
        assert_eq!(
            ValueOutput::for_call(&format!("pg_catalog.{name}"), None),
            Some(expected)
        );
        assert_eq!(ValueOutput::for_call(&format!("other.{name}"), None), None);
    }
    binding.name = "pg_catalog.quote_literal".into();
    binding.builtin_oid = Some(
        super::bootstrap_routines_named("lower")[0]
            .identity()
            .nonzero_oid(),
    );
    assert!(ValueOutput::for_call("quote_literal", Some(&binding)).is_none());
    binding.builtin = false;
    binding.object_id = Some([9; 16]);
    binding.builtin_oid = None;
    assert!(ValueOutput::for_call("quote_literal", Some(&binding)).is_none());
}
