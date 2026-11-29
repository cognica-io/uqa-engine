//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Apache AGE catalog synthesis: `ag_catalog.ag_graph`,
//! `ag_catalog.ag_label`, and the namespace, relation, attribute,
//! sequence, and type rows that mirror every named graph into the
//! `PostgreSQL` catalogs the way the extension does.
//!
//! AGE keeps one schema per graph. The schema holds the default
//! `_ag_label_vertex` / `_ag_label_edge` relations, one relation per user
//! label, the `_label_id_seq` sequence, and one `<label>_id_seq` sequence
//! per label. The context stores graphs natively, so these rows are derived
//! from the graph registry instead of physical tables.

use uqa_core::Value;
use uqa_graph::{GraphLabelInfo, LabelKind};
use uqa_sql::expr::quote_ident;
use uqa_sql::{ResultRow, SQLError};

use super::helpers::oids::{current_user_name, current_user_oid, relation_oid, schema_oid};
use super::helpers::rows::{bool_value, catalog_name, int_value, row, str_value};
use super::pg_catalog::pg_class_row;
use super::schema::{ag_catalog_type_oid, AG_CATALOG_SCHEMA};
use crate::catalog::{CatalogReadView, RelationNameResolution};
use uqa_sql::catalog::graph_oids::LabelCatalogOids;

/// AGE `_label_id_seq`: the per-graph label id allocator.
const LABEL_ID_SEQUENCE: &str = "_label_id_seq";
/// AGE label id domain bound (`label_id` is `int` in `1..=65535`).
const MAX_LABEL_ID: i64 = 65_535;
/// AGE per-label sequences run over the 48-bit entry id space.
const MAX_ENTRY_ID: i64 = (1_i64 << 48) - 1;

pub use crate::catalog::graph::{
    graph_catalog_entries, resolve_age_label_relation, resolve_age_label_relation_name,
};

pub fn build_age_label_relation_rows(
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    name: &str,
) -> Result<Option<Vec<ResultRow>>, SQLError> {
    let Some(relation) = resolve_age_label_relation(catalog, resolution, name)? else {
        return Ok(None);
    };
    let rows = match relation.label.kind {
        LabelKind::Vertex => catalog
            .graph_vertices(&relation.graph)?
            .ok_or_else(|| {
                SQLError::Internal(format!(
                    "AGE label relation `{name}` resolved after graph `{}` disappeared",
                    relation.graph
                ))
            })?
            .into_iter()
            .filter(|vertex| relation.includes_graphid(vertex.vertex_id))
            .map(|vertex| {
                Ok(row([
                    ("id", graphid_value(vertex.vertex_id)?),
                    (
                        "properties",
                        Value::Str(uqa_graph::agtype::render(&Value::Map(vertex.properties))),
                    ),
                ]))
            })
            .collect::<Result<Vec<_>, SQLError>>()?,
        LabelKind::Edge => catalog
            .graph_edges(&relation.graph)?
            .ok_or_else(|| {
                SQLError::Internal(format!(
                    "AGE label relation `{name}` resolved after graph `{}` disappeared",
                    relation.graph
                ))
            })?
            .into_iter()
            .filter(|edge| relation.includes_graphid(edge.edge_id))
            .map(|edge| {
                Ok(row([
                    ("id", graphid_value(edge.edge_id)?),
                    ("start_id", graphid_value(edge.source_id)?),
                    ("end_id", graphid_value(edge.target_id)?),
                    (
                        "properties",
                        Value::Str(uqa_graph::agtype::render(&Value::Map(edge.properties))),
                    ),
                ]))
            })
            .collect::<Result<Vec<_>, SQLError>>()?,
    };
    Ok(Some(rows))
}

fn graphid_value(graphid: u64) -> Result<Value, SQLError> {
    i64::try_from(graphid).map(Value::Int).map_err(|_| {
        SQLError::Internal(format!(
            "AGE graphid {graphid} exceeds the signed 64-bit graphid range"
        ))
    })
}

/// `ag_graph.graphid` of a named graph, which is the OID of its schema.
pub fn graph_oid(catalog: &CatalogReadView, graph: &str) -> i64 {
    super::helpers::oids::namespace_oid(catalog, graph)
}

/// The OIDs a label recorded when it was created; `None` for a label created before OIDs were recorded, which derives them from its name.
fn recorded_label_oids<'a>(
    catalog: &'a CatalogReadView,
    graph: &str,
    label: &GraphLabelInfo,
) -> Option<&'a LabelCatalogOids> {
    catalog.graph_catalog_oids(graph)?.labels.get(&label.id)
}

/// `pg_class.oid` of a label relation.
pub fn label_relation_oid(catalog: &CatalogReadView, graph: &str, label: &GraphLabelInfo) -> i64 {
    label_relation_oid_by_id(catalog, graph, &label.name, label.id)
}

pub(super) fn label_relation_oid_by_id(
    catalog: &CatalogReadView,
    graph: &str,
    name: &str,
    id: u32,
) -> i64 {
    catalog
        .graph_catalog_oids(graph)
        .and_then(|oids| oids.labels.get(&id))
        .map_or_else(
            || relation_oid("r", graph, name),
            |oids| i64::from(oids.relation.relation),
        )
}

/// `pg_class.oid` of the label relation named `label`, whose id the graph's label registry gives.
pub fn named_label_relation_oid(
    catalog: &CatalogReadView,
    graph: &str,
    label: &str,
) -> Result<i64, SQLError> {
    Ok(catalog.graph_label_identity(graph, label)?.map_or_else(
        || relation_oid("r", graph, label),
        |(id, _)| label_relation_oid_by_id(catalog, graph, label, id),
    ))
}

/// `regclass` text of a label relation, quoted like `PostgreSQL` prints
/// relation names outside the search path.
pub fn label_relation_regclass(graph: &str, label: &str) -> String {
    format!("{}.{}", quote_ident(graph), quote_ident(label))
}

/// `ag_label.seq_name` of a label.
pub fn label_sequence_name(label: &str) -> String {
    format!("{label}_id_seq")
}

pub fn build_ag_graph(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    Ok(catalog
        .read_graph_names()?
        .into_iter()
        .map(|name| {
            row([
                ("graphid", int_value(graph_oid(catalog, &name))),
                ("name", str_value(name.clone())),
                ("namespace", str_value(name)),
            ])
        })
        .collect())
}

pub fn build_ag_label(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    let mut out = Vec::new();
    for entry in graph_catalog_entries(catalog)? {
        for label in &entry.labels {
            out.push(row([
                ("name", str_value(label.name.clone())),
                ("graph", int_value(graph_oid(catalog, &entry.name))),
                ("id", int_value(i64::from(label.id))),
                ("kind", str_value(label.kind.as_char().to_string())),
                (
                    "relation",
                    int_value(label_relation_oid(catalog, &entry.name, label)),
                ),
                ("seq_name", str_value(label_sequence_name(&label.name))),
            ]));
        }
    }
    Ok(out)
}

/// `pg_class.reltuples` of a label relation. The default label relations
/// physically hold only the unlabeled entities; user label relations hold
/// the entities that carry their label.
fn label_relation_tuples(
    catalog: &CatalogReadView,
    graph: &str,
    label: &GraphLabelInfo,
) -> Result<f64, SQLError> {
    let stored_label = if label.id == uqa_graph::VERTEX_DEFAULT_LABEL_ID
        || label.id == uqa_graph::EDGE_DEFAULT_LABEL_ID
    {
        ""
    } else {
        label.name.as_str()
    };
    Ok(catalog
        .graph_label_count(graph, stored_label, label.kind)?
        .unwrap_or(0) as f64)
}

/// AGE label relations expose `id graphid, properties agtype` for
/// vertices and `id graphid, start_id graphid, end_id graphid,
/// properties agtype` for edges.
fn label_columns(kind: LabelKind) -> &'static [(&'static str, &'static str)] {
    match kind {
        LabelKind::Vertex => &[("id", "graphid"), ("properties", "agtype")],
        LabelKind::Edge => &[
            ("id", "graphid"),
            ("start_id", "graphid"),
            ("end_id", "graphid"),
            ("properties", "agtype"),
        ],
    }
}

/// `pg_class` rows for every label relation and label sequence of every
/// graph.
pub fn age_pg_class_rows(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    let mut out = Vec::new();
    for entry in graph_catalog_entries(catalog)? {
        let graph_oids = catalog.graph_catalog_oids(&entry.name);
        let mut label_sequence =
            pg_class_row(catalog, &entry.name, LABEL_ID_SEQUENCE, "S", 0, 0.0, false);
        if let Some(oids) = graph_oids {
            label_sequence.insert("oid".into(), int_value(i64::from(oids.label_sequence)));
        }
        out.push(label_sequence);
        for label in &entry.labels {
            let natts = i64::try_from(label_columns(label.kind).len())
                .map_err(|_| SQLError::Internal("label column count".into()))?;
            let recorded = recorded_label_oids(catalog, &entry.name, label);
            let mut relation = pg_class_row(
                catalog,
                &entry.name,
                &label.name,
                "r",
                natts,
                label_relation_tuples(catalog, &entry.name, label)?,
                false,
            );
            let mut sequence = pg_class_row(
                catalog,
                &entry.name,
                &label_sequence_name(&label.name),
                "S",
                0,
                0.0,
                false,
            );
            if let Some(oids) = recorded {
                relation.insert("oid".into(), int_value(i64::from(oids.relation.relation)));
                relation.insert(
                    "reltype".into(),
                    int_value(i64::from(oids.relation.reltype())),
                );
                sequence.insert("oid".into(), int_value(i64::from(oids.sequence)));
            }
            out.push(relation);
            out.push(sequence);
        }
    }
    Ok(out)
}

/// `pg_attribute` rows for the columns of every label relation.
pub fn age_pg_attribute_rows(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    let mut out = Vec::new();
    for entry in graph_catalog_entries(catalog)? {
        for label in &entry.labels {
            let relid = label_relation_oid(catalog, &entry.name, label);
            for (index, (column, type_name)) in label_columns(label.kind).iter().enumerate() {
                let attnum = i64::try_from(index + 1)
                    .map_err(|_| SQLError::Internal("label attribute number".into()))?;
                out.push(age_pg_attribute_row(relid, attnum, column, type_name));
            }
        }
    }
    Ok(out)
}

fn age_pg_attribute_row(relid: i64, attnum: i64, column: &str, type_name: &str) -> ResultRow {
    // `graphid` is a fixed 8-byte pass-by-value type; `agtype` is a
    // varlena defined `LIKE = jsonb`.
    let (attlen, byval, align, storage) = match type_name {
        "graphid" => (8, true, "d", "p"),
        _ => (-1, false, "i", "x"),
    };
    row([
        ("attrelid", int_value(relid)),
        ("attname", str_value(column)),
        (
            "atttypid",
            int_value(i64::from(ag_catalog_type_oid(type_name))),
        ),
        ("attstattarget", Value::Null),
        ("attlen", int_value(attlen)),
        ("attnum", int_value(attnum)),
        ("attndims", int_value(0)),
        ("atttypmod", int_value(-1)),
        ("attbyval", bool_value(byval)),
        ("attalign", str_value(align)),
        ("attstorage", str_value(storage)),
        ("attcompression", str_value("")),
        (
            "attnotnull",
            bool_value(matches!(column, "id" | "start_id" | "end_id")),
        ),
        ("atthasdef", bool_value(column == "id")),
        ("atthasmissing", bool_value(false)),
        ("attidentity", str_value("")),
        ("attgenerated", str_value("")),
        ("attisdropped", bool_value(false)),
        ("attislocal", bool_value(true)),
        ("attinhcount", int_value(0)),
        ("attcollation", int_value(0)),
        ("attacl", Value::Null),
        ("attoptions", Value::Null),
        ("attfdwoptions", Value::Null),
        ("attmissingval", Value::Null),
    ])
}

/// `pg_sequences` rows for `_label_id_seq` and every `<label>_id_seq`.
pub fn age_pg_sequences_rows(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    let mut out = Vec::new();
    for entry in graph_catalog_entries(catalog)? {
        let next_label_id = catalog
            .graph_next_label_id(&entry.name)?
            .unwrap_or(uqa_graph::FIRST_USER_LABEL_ID);
        let last_label_id = i64::from(next_label_id).saturating_sub(1);
        out.push(age_pg_sequence_row(
            &entry.name,
            LABEL_ID_SEQUENCE,
            "integer",
            MAX_LABEL_ID,
            (last_label_id >= i64::from(uqa_graph::FIRST_USER_LABEL_ID)).then_some(last_label_id),
        ));
        for label in &entry.labels {
            let last_value = i64::try_from(label.last_sequence).unwrap_or(i64::MAX);
            out.push(age_pg_sequence_row(
                &entry.name,
                &label_sequence_name(&label.name),
                "bigint",
                MAX_ENTRY_ID,
                (last_value > 0).then_some(last_value),
            ));
        }
    }
    Ok(out)
}

fn age_pg_sequence_row(
    schema: &str,
    name: &str,
    data_type: &str,
    max_value: i64,
    last_value: Option<i64>,
) -> ResultRow {
    row([
        ("schemaname", str_value(schema)),
        ("sequencename", str_value(name)),
        ("sequenceowner", str_value(current_user_name())),
        ("data_type", str_value(data_type)),
        ("start_value", int_value(1)),
        ("min_value", int_value(1)),
        ("max_value", int_value(max_value)),
        ("increment_by", int_value(1)),
        ("cycle", bool_value(false)),
        ("cache_size", int_value(1)),
        ("last_value", last_value.map_or(Value::Null, int_value)),
    ])
}

/// `information_schema.tables` rows for the label relations.
pub fn age_info_table_rows(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    let mut out = Vec::new();
    for entry in graph_catalog_entries(catalog)? {
        for label in &entry.labels {
            out.push(row([
                ("table_catalog", catalog_name()),
                ("table_schema", str_value(entry.name.clone())),
                ("table_name", str_value(label.name.clone())),
                ("table_type", str_value("BASE TABLE")),
                ("self_referencing_column_name", Value::Null),
                ("reference_generation", Value::Null),
                ("user_defined_type_catalog", Value::Null),
                ("user_defined_type_schema", Value::Null),
                ("user_defined_type_name", Value::Null),
                ("is_insertable_into", str_value("YES")),
                ("is_typed", str_value("NO")),
                ("commit_action", Value::Null),
            ]));
        }
    }
    Ok(out)
}

/// `information_schema.columns` rows for the label relations.
pub(super) fn age_info_column_rows(
    catalog: &CatalogReadView,
    request: &super::CatalogRequest,
) -> Result<Vec<ResultRow>, SQLError> {
    let mut out = Vec::new();
    for entry in graph_catalog_entries(catalog)? {
        for label in &entry.labels {
            if !request.matches_relation(&entry.name, &label.name) {
                continue;
            }
            for (index, (column, type_name)) in label_columns(label.kind).iter().enumerate() {
                if !request.matches_name("column_name", column) {
                    continue;
                }
                let ordinal = i64::try_from(index + 1)
                    .map_err(|_| SQLError::Internal("label column ordinal".into()))?;
                #[cfg(test)]
                super::information_schema::COLUMN_ROWS
                    .set(super::information_schema::COLUMN_ROWS.get() + 1);
                out.push(row([
                    ("table_catalog", catalog_name()),
                    ("table_schema", str_value(entry.name.clone())),
                    ("table_name", str_value(label.name.clone())),
                    ("column_name", str_value(*column)),
                    ("ordinal_position", int_value(ordinal)),
                    (
                        "column_default",
                        if *column == "id" && request.includes("column_default") {
                            str_value(format!(
                                "_graphid((_label_id('{}'::name, '{}'::name))::integer, nextval('{}'::regclass))",
                                entry.name,
                                label.name,
                                label_relation_regclass(
                                    &entry.name,
                                    &label_sequence_name(&label.name)
                                )
                            ))
                        } else {
                            Value::Null
                        },
                    ),
                    (
                        "is_nullable",
                        str_value(if *column == "id" { "NO" } else { "YES" }),
                    ),
                    ("data_type", str_value("USER-DEFINED")),
                    ("character_maximum_length", Value::Null),
                    ("character_octet_length", Value::Null),
                    ("numeric_precision", Value::Null),
                    ("numeric_precision_radix", Value::Null),
                    ("numeric_scale", Value::Null),
                    ("datetime_precision", Value::Null),
                    ("interval_type", Value::Null),
                    ("interval_precision", Value::Null),
                    ("character_set_catalog", Value::Null),
                    ("character_set_schema", Value::Null),
                    ("character_set_name", Value::Null),
                    ("collation_catalog", Value::Null),
                    ("collation_schema", Value::Null),
                    ("collation_name", Value::Null),
                    ("domain_catalog", Value::Null),
                    ("domain_schema", Value::Null),
                    ("domain_name", Value::Null),
                    ("udt_catalog", catalog_name()),
                    ("udt_schema", str_value(AG_CATALOG_SCHEMA)),
                    ("udt_name", str_value(*type_name)),
                    ("scope_catalog", Value::Null),
                    ("scope_schema", Value::Null),
                    ("scope_name", Value::Null),
                    ("maximum_cardinality", Value::Null),
                    ("dtd_identifier", str_value(ordinal.to_string())),
                    ("is_self_referencing", str_value("NO")),
                    ("is_identity", str_value("NO")),
                    ("identity_generation", Value::Null),
                    ("identity_start", Value::Null),
                    ("identity_increment", Value::Null),
                    ("identity_maximum", Value::Null),
                    ("identity_minimum", Value::Null),
                    ("identity_cycle", str_value("NO")),
                    ("is_generated", str_value("NEVER")),
                    ("generation_expression", Value::Null),
                    ("is_updatable", str_value("YES")),
                ]));
            }
        }
    }
    Ok(out)
}

/// `pg_type` rows for the AGE extension types: `agtype` (defined
/// `LIKE = jsonb`), the fixed 8-byte `graphid`, and their array types.
/// The `label_id` / `label_kind` domains are emitted with the other
/// domains by the `pg_type` builder.
pub fn age_pg_type_rows() -> Vec<ResultRow> {
    let namespace = schema_oid(AG_CATALOG_SCHEMA);
    let [agtype, agtype_array, graphid, graphid_array] = age_type_oids();
    vec![
        age_pg_type_row(AgeTypeRow {
            oid: agtype,
            name: "agtype",
            namespace,
            len: -1,
            by_value: false,
            category: "U",
            subscript: 0,
            element_oid: 0,
            array_oid: agtype_array,
            io: ("agtype_in", "agtype_out", "agtype_recv", "agtype_send"),
            align: "i",
            storage: "x",
        }),
        age_pg_type_row(AgeTypeRow {
            oid: agtype_array,
            name: "_agtype",
            namespace,
            len: -1,
            by_value: false,
            category: "A",
            subscript: 6179,
            element_oid: agtype,
            array_oid: 0,
            io: ("array_in", "array_out", "array_recv", "array_send"),
            align: "i",
            storage: "x",
        }),
        age_pg_type_row(AgeTypeRow {
            oid: graphid,
            name: "graphid",
            namespace,
            len: 8,
            by_value: true,
            category: "U",
            subscript: 0,
            element_oid: 0,
            array_oid: graphid_array,
            io: ("graphid_in", "graphid_out", "graphid_recv", "graphid_send"),
            align: "d",
            storage: "p",
        }),
        age_pg_type_row(AgeTypeRow {
            oid: graphid_array,
            name: "_graphid",
            namespace,
            len: -1,
            by_value: false,
            category: "A",
            subscript: 6179,
            element_oid: graphid,
            array_oid: 0,
            io: ("array_in", "array_out", "array_recv", "array_send"),
            align: "d",
            storage: "x",
        }),
    ]
}

struct AgeTypeRow {
    oid: i64,
    name: &'static str,
    namespace: i64,
    len: i64,
    by_value: bool,
    category: &'static str,
    subscript: i64,
    element_oid: i64,
    array_oid: i64,
    io: (&'static str, &'static str, &'static str, &'static str),
    align: &'static str,
    storage: &'static str,
}

fn age_pg_type_row(ty: AgeTypeRow) -> ResultRow {
    let (input, output, receive, send) = ty.io;
    row([
        ("oid", int_value(ty.oid)),
        ("typname", str_value(ty.name)),
        ("typnamespace", int_value(ty.namespace)),
        ("typowner", int_value(current_user_oid())),
        ("typlen", int_value(ty.len)),
        ("typbyval", bool_value(ty.by_value)),
        ("typtype", str_value("b")),
        ("typcategory", str_value(ty.category)),
        ("typispreferred", bool_value(false)),
        ("typisdefined", bool_value(true)),
        ("typdelim", str_value(",")),
        ("typrelid", int_value(0)),
        ("typsubscript", int_value(ty.subscript)),
        ("typelem", int_value(ty.element_oid)),
        ("typarray", int_value(ty.array_oid)),
        ("typinput", str_value(input)),
        ("typoutput", str_value(output)),
        ("typreceive", str_value(receive)),
        ("typsend", str_value(send)),
        ("typmodin", str_value("-")),
        ("typmodout", str_value("-")),
        ("typanalyze", str_value("-")),
        ("typalign", str_value(ty.align)),
        ("typstorage", str_value(ty.storage)),
        ("typnotnull", bool_value(false)),
        ("typbasetype", int_value(0)),
        ("typtypmod", int_value(-1)),
        ("typndims", int_value(0)),
        ("typcollation", int_value(0)),
        ("typdefaultbin", Value::Null),
        ("typdefault", Value::Null),
        ("typacl", Value::Null),
    ])
}

pub(super) fn age_type_oids() -> [i64; 4] {
    ["agtype", "_agtype", "graphid", "_graphid"].map(|name| i64::from(ag_catalog_type_oid(name)))
}
