//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project the installed text search objects and their ordered mappings.

use super::super::helpers::rows::{int_value, row, str_value};
use uqa_core::{catalog_role::RoleIdentity, Value};
use uqa_sql::{
    catalog::{
        oids::schema_oid,
        text_search::{default_token_types, CONFIGURATIONS, DEFAULT_PARSER_OID, TEMPLATES},
    },
    ResultRow,
};

pub(in crate::catalog::projection) fn configurations() -> Vec<ResultRow> {
    let namespace = schema_oid("pg_catalog");
    CONFIGURATIONS
        .iter()
        .map(|config| {
            row([
                ("oid", int_value(config.oid)),
                ("cfgname", str_value(config.name)),
                ("cfgnamespace", int_value(namespace)),
                ("cfgowner", int_value(RoleIdentity::BOOTSTRAP.oid)),
                ("cfgparser", int_value(DEFAULT_PARSER_OID)),
            ])
        })
        .collect()
}

pub(in crate::catalog::projection) fn mappings() -> Vec<ResultRow> {
    CONFIGURATIONS
        .iter()
        .flat_map(|config| {
            default_token_types().filter_map(move |(token, _, _)| {
                let dictionary = config.dictionary_for_token(token)?;
                Some(row([
                    ("mapcfg", int_value(config.oid)),
                    ("maptokentype", int_value(i64::from(token))),
                    ("mapseqno", int_value(1)),
                    ("mapdict", int_value(dictionary)),
                ]))
            })
        })
        .collect()
}

pub(in crate::catalog::projection) fn dictionaries() -> Vec<ResultRow> {
    let namespace = schema_oid("pg_catalog");
    CONFIGURATIONS
        .iter()
        .map(|config| {
            let dict = &config.dictionary;
            row([
                ("oid", int_value(dict.oid)),
                ("dictname", str_value(dict.name)),
                ("dictnamespace", int_value(namespace)),
                ("dictowner", int_value(RoleIdentity::BOOTSTRAP.oid)),
                ("dicttemplate", int_value(dict.template_oid)),
                (
                    "dictinitoption",
                    dict.options.map_or(Value::Null, str_value),
                ),
            ])
        })
        .collect()
}

pub(in crate::catalog::projection) fn parsers() -> Vec<ResultRow> {
    vec![row([
        ("oid", int_value(DEFAULT_PARSER_OID)),
        ("prsname", str_value("default")),
        ("prsnamespace", int_value(schema_oid("pg_catalog"))),
        ("prsstart", int_value(3717)),
        ("prstoken", int_value(3718)),
        ("prsend", int_value(3719)),
        ("prsheadline", int_value(3720)),
        ("prslextype", int_value(3721)),
    ])]
}

pub fn parser_oid(
    context: &crate::catalog::context::CatalogContext<'_>,
    name: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<i64, uqa_sql::SQLError> {
    use super::super::regtypes::input::installed::{self, InstalledObject};
    installed::resolve(
        context,
        InstalledObject::TextSearchParser,
        name,
        false,
        control,
    )
}

pub(in crate::catalog::projection) fn templates() -> Vec<ResultRow> {
    let namespace = schema_oid("pg_catalog");
    TEMPLATES
        .iter()
        .map(|template| {
            row([
                ("oid", int_value(template.oid)),
                ("tmplname", str_value(template.name)),
                ("tmplnamespace", int_value(namespace)),
                ("tmplinit", int_value(template.init)),
                ("tmpllexize", int_value(template.lexize)),
            ])
        })
        .collect()
}
