//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The declared polymorphic and wildcard signatures used by retained call nodes.

use super::boolean_text;
use crate::catalog::aggregates::builtin_aggregates;
use crate::catalog::builtin_routines::{
    bootstrap_routine_by_oid, BuiltinRoutineCatalogEntry, PG18_BUILTIN_ROUTINE_GROUPS,
};

#[test]
fn catalog_call_signatures_match_postgresql() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("call_signatures.json")).unwrap();
    for row in fixture["rows"].as_array().unwrap() {
        let oid = row[0].as_str().unwrap().parse::<i64>().unwrap();
        let routine = bootstrap_routine_by_oid(oid).unwrap();
        assert_eq!(
            serde_json::to_value(signature(routine)).unwrap(),
            *row,
            "OID {oid}"
        );
    }
}

// PostgreSQL 18.4 supplies both sides of the join, in pg_aggregate.aggfnoid order.
#[test]
fn every_postgresql_aggregate_has_its_own_routine_signature() {
    let mut expected = include_str!("aggregate_signatures.tsv").lines().skip(1);
    let routines = PG18_BUILTIN_ROUTINE_GROUPS
        .iter()
        .copied()
        .flatten()
        .filter(|routine| routine.kind == "a")
        .count();
    assert_eq!(routines, expected.clone().count());
    for aggregate in builtin_aggregates() {
        let oid = i64::from(aggregate.fn_oid);
        let routine = bootstrap_routine_by_oid(oid).unwrap();
        assert_eq!(routine.kind, "a", "OID {oid}");
        let mut row = signature(routine);
        row.extend([
            Some(routine.default_arguments.to_string()),
            (!routine.argument_names.is_empty())
                .then(|| format!("{{{}}}", routine.argument_names.join(","))),
            Some(char::from(aggregate.kind).to_string()),
            Some(aggregate.num_direct_args.to_string()),
        ]);
        let actual = row
            .iter()
            .map(|field| field.as_deref().unwrap_or(r"\N"))
            .collect::<Vec<_>>()
            .join("\t");
        assert_eq!(actual, expected.next().unwrap(), "OID {oid}");
    }
    assert_eq!(expected.next(), None);
}

fn signature(routine: &BuiltinRoutineCatalogEntry) -> Vec<Option<String>> {
    let array = |items: Option<Vec<String>>| items.map(|items| format!("{{{}}}", items.join(",")));
    vec![
        Some(routine.oid.to_string()),
        Some(routine.name.into()),
        Some(routine.return_type.to_string()),
        Some(
            routine
                .argument_types
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(" "),
        ),
        array(
            routine
                .all_argument_types()
                .map(|types| types.iter().map(i64::to_string).collect()),
        ),
        array(
            routine
                .argument_modes()
                .map(|modes| modes.iter().map(|mode| (*mode).to_owned()).collect()),
        ),
        Some(routine.variadic_type().to_string()),
        Some(boolean_text(routine.strict).into()),
        Some(routine.volatility.into()),
        Some(routine.parallel.into()),
        Some(boolean_text(routine.leakproof).into()),
        Some(routine.source.into()),
    ]
}
