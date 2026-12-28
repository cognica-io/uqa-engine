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
        text_search::{DEFAULT_PARSER, TEMPLATES},
        PG_CATALOG_SCHEMA,
    },
    ResultRow,
};

pub(in crate::catalog::projection) fn configurations(
    catalog: &crate::catalog::CatalogReadView,
) -> Vec<ResultRow> {
    catalog
        .snapshot()
        .definitions
        .text_search_definitions
        .configurations()
        .map(|config| {
            row([
                ("oid", int_value(i64::from(config.oid))),
                ("cfgname", str_value(config.name)),
                (
                    "cfgnamespace",
                    int_value(crate::catalog::projection::schema_object_oid(
                        catalog,
                        config.schema,
                    )),
                ),
                ("cfgowner", int_value(config.owner.oid)),
                ("cfgparser", int_value(i64::from(config.parser))),
            ])
        })
        .collect()
}

pub(in crate::catalog::projection) fn mappings(
    catalog: &crate::catalog::CatalogReadView,
) -> Vec<ResultRow> {
    catalog
        .snapshot()
        .definitions
        .text_search_definitions
        .configurations()
        .flat_map(|config| {
            config.mappings().map(move |(token, position, dict)| {
                row([
                    ("mapcfg", int_value(i64::from(config.oid))),
                    ("maptokentype", int_value(i64::from(token))),
                    ("mapseqno", int_value(i64::from(position))),
                    ("mapdict", int_value(i64::from(dict))),
                ])
            })
        })
        .collect()
}

pub(in crate::catalog::projection) fn dictionaries(
    catalog: &crate::catalog::CatalogReadView,
) -> Vec<ResultRow> {
    let namespace = schema_oid(PG_CATALOG_SCHEMA);
    catalog
        .snapshot()
        .definitions
        .text_search_definitions
        .dictionaries()
        .map(|dict| {
            row([
                ("oid", int_value(i64::from(dict.oid))),
                ("dictname", str_value(dict.name)),
                ("dictnamespace", int_value(namespace)),
                ("dictowner", int_value(RoleIdentity::BOOTSTRAP.oid)),
                ("dicttemplate", int_value(i64::from(dict.template_oid))),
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
        ("oid", int_value(i64::from(DEFAULT_PARSER.oid))),
        ("prsname", str_value(DEFAULT_PARSER.name)),
        ("prsnamespace", int_value(schema_oid(PG_CATALOG_SCHEMA))),
        ("prsstart", int_value(DEFAULT_PARSER.start)),
        ("prstoken", int_value(DEFAULT_PARSER.token)),
        ("prsend", int_value(DEFAULT_PARSER.end)),
        ("prsheadline", int_value(DEFAULT_PARSER.headline)),
        ("prslextype", int_value(DEFAULT_PARSER.lex_type)),
    ])]
}

pub fn parser_oid(
    context: &crate::catalog::context::CatalogContext<'_>,
    name: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<i64, uqa_sql::SQLError> {
    use super::super::regtypes::input::namespaced::{self, NamespacedObject};
    namespaced::resolve(context, NamespacedObject::Parser, name, false, control)
}

pub(in crate::catalog::projection) fn templates() -> Vec<ResultRow> {
    let namespace = schema_oid(PG_CATALOG_SCHEMA);
    TEMPLATES
        .iter()
        .map(|template| {
            row([
                ("oid", int_value(i64::from(template.oid))),
                ("tmplname", str_value(template.name)),
                ("tmplnamespace", int_value(namespace)),
                ("tmplinit", int_value(i64::from(template.init))),
                ("tmpllexize", int_value(i64::from(template.lexize))),
            ])
        })
        .collect()
}
