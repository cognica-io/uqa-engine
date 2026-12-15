//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Compile the `PostgreSQL` bootstrap extract into borrowed routine metadata.

use serde::Deserialize;
use std::{fmt::Debug, fmt::Write as _, fs, path::Path};

const SOURCE: &str = "src/catalog/aggregates/pg18-procedures.json";

#[derive(Deserialize)]
struct Catalog {
    rows: Vec<Procedure>,
}

#[derive(Deserialize)]
struct Procedure {
    oid: u32,
    proname: String,
    prokind: String,
    prorettype: u32,
    proargtypes: Vec<u32>,
    proallargtypes: Option<Vec<u32>>,
    proargmodes: Option<Vec<String>>,
    provariadic: u32,
    proisstrict: bool,
    provolatile: String,
    proparallel: String,
    proleakproof: bool,
    prosrc: String,
    pronargdefaults: usize,
    proargdefaults: Option<String>,
    proargnames: Option<Vec<String>>,
}

fn optional_slice<T: Debug>(values: Option<&[T]>) -> String {
    values.map_or_else(|| "None".into(), |items| format!("Some(&{items:?})"))
}

pub(super) fn compile(output: &Path) {
    println!("cargo:rerun-if-changed={SOURCE}");
    let source = fs::read(SOURCE).expect("aggregate bootstrap data");
    let mut catalog: Catalog = serde_json::from_slice(&source).expect("pg_proc bootstrap rows");
    catalog.rows.sort_unstable_by_key(|row| row.oid);
    let mut rows = String::from("&[\n");
    let mut previous = None;
    for row in catalog.rows {
        assert_ne!(previous, Some(row.oid), "duplicate pg_proc OID {}", row.oid);
        previous = Some(row.oid);
        writeln!(
            rows,
            "Procedure {{ operation: super::AggregateOperation::local({name:?}), entry: BuiltinRoutineCatalogEntry {{
            oid: {oid}, name: {name:?}, kind: {kind:?}, strict: {strict},
            volatility: {volatility:?}, parallel: {parallel:?}, leakproof: {leakproof},
            return_type: {result}, argument_types: &{args:?}, argument_names: &{names:?},
            default_arguments: {defaults}, argument_defaults: {default_expr:?}, source: {source:?},
        }}, all_argument_types: {all_args}, argument_modes: {modes}, variadic_type: {variadic} }},",
            oid = row.oid,
            name = row.proname,
            kind = row.prokind,
            strict = row.proisstrict,
            volatility = row.provolatile,
            parallel = row.proparallel,
            leakproof = row.proleakproof,
            result = row.prorettype,
            args = row.proargtypes,
            names = row.proargnames.as_deref().unwrap_or_default(),
            defaults = row.pronargdefaults,
            default_expr = row.proargdefaults,
            source = row.prosrc,
            all_args = optional_slice(row.proallargtypes.as_deref()),
            modes = optional_slice(row.proargmodes.as_deref()),
            variadic = row.provariadic,
        )
        .expect("aggregate catalog entry");
    }
    rows.push_str("]\n");
    fs::write(output.join("pg18_aggregate_procedures.rs"), rows).expect("aggregate catalog output");
}
