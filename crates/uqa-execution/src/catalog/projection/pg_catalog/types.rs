//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Static `pg_type` and `pg_range` projection.

mod builtins;
mod identities;
pub(in crate::catalog::projection) use identities::builtin_type_identity_by_name;
mod pseudo;
mod ranges;
mod shells;
pub use ranges::build_pg_range_with_catalog;
mod special;
pub(in crate::catalog::projection) use builtins::builtin_type_oid_in_use;
mod operator_types;
mod routine_internal;

fn routine_and_operator_types() -> impl Iterator<Item = PgTypeCatalogMetadata<'static>> {
    pseudo::metadata()
        .chain(routine_internal::metadata())
        .chain(operator_types::metadata())
}

pub(super) struct AttributeStorage {
    pub oid: i64,
    pub len: i64,
    pub by_value: bool,
    pub align: &'static str,
    pub storage: &'static str,
}

impl AttributeStorage {
    pub(super) fn declared(ty: &ColumnType) -> Self {
        Self {
            oid: pg_type_oid(ty),
            len: pg_type_len(ty),
            by_value: pg_type_by_value(ty),
            align: pg_type_align(ty),
            storage: pg_type_storage(ty),
        }
    }

    pub(super) fn btree_key(ty: &ColumnType) -> Result<Self, uqa_sql::SQLError> {
        let class = uqa_sql::catalog::index::operator_classes::default_btree_operator_class(ty);
        let Some(oid) = class.and_then(|class| class.storage_type_oid()) else {
            return Ok(Self::declared(ty));
        };
        uqa_sql::catalog::type_metadata::builtin_scalar_type(oid)
            .map(Self::declared)
            .ok_or_else(|| {
                uqa_sql::SQLError::Internal(format!("missing B-tree key storage type {oid}"))
            })
    }
}

/// Use the same `typtype` as the catalog descriptor for the target of a transform.
pub(crate) fn builtin_type_is_pseudo(oid: u32) -> bool {
    let oid = i64::from(oid);
    builtins::CATALOG_TYPES
        .iter()
        .any(|(ty, _, _, kind)| *kind == "p" && pg_type_oid(ty) == oid)
        || routine_and_operator_types()
            .chain(special::metadata())
            .any(|ty| ty.kind == "p" && ty.oid == oid)
}

pub(crate) fn builtin_accepts_cast(oid: u32) -> bool {
    builtin_type_oid_in_use(i64::from(oid)) && !builtin_type_is_pseudo(oid)
}

pub(crate) fn builtin_accepts_transform(
    oid: u32,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<bool, uqa_sql::SQLError> {
    Ok(builtin_accepts_cast(oid)
        && uqa_sql::catalog::system_catalog_domain_with_control(oid, control)?.is_none())
}

#[cfg(test)]
thread_local! {
    pub(crate) static TYPE_PROJECTION_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

use uqa_core::Value;
use uqa_sql::ast::{ColumnType, RangeSubtype};
use uqa_sql::ResultRow;

use crate::catalog::CatalogReadView;

use super::super::helpers::oids::{current_user_oid, namespace_oid, schema_oid};
use super::super::helpers::rows::{bool_value, int_value, row, str_value};
use super::super::helpers::type_metadata::{
    pg_type_align, pg_type_array_oid, pg_type_by_value, pg_type_collation_oid, pg_type_element_oid,
    pg_type_len, pg_type_oid, pg_type_routine_oids, pg_type_storage, pg_type_subscript_handler,
    PgTypeRoutineOids,
};

/// The `pg_type` rows with `typdefault` left NULL, for the `reg*` output catalog: printing a domain default may print a `reg*` constant, whose output function reads that catalog.
pub fn build_pg_type_without_defaults(
    catalog: &CatalogReadView,
    resolution: &crate::catalog::RelationNameResolution,
) -> Result<Vec<ResultRow>, uqa_sql::SQLError> {
    build_pg_type_rows(
        None,
        catalog,
        resolution,
        false,
        &super::super::CatalogRequest::default(),
    )
}

pub(crate) fn build_requested_pg_type(
    context: &crate::catalog::context::CatalogContext<'_>,
    catalog: &CatalogReadView,
    resolution: &crate::catalog::RelationNameResolution,
    request: &super::super::CatalogRequest,
) -> Result<Vec<ResultRow>, uqa_sql::SQLError> {
    build_pg_type_rows(
        Some(context),
        catalog,
        resolution,
        request.includes("typdefault") || request.includes("typdefaultbin"),
        request,
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "preserves catalog column and OID order"
)]
fn build_pg_type_rows(
    context: Option<&crate::catalog::context::CatalogContext<'_>>,
    catalog: &CatalogReadView,
    _resolution: &crate::catalog::RelationNameResolution,
    with_defaults: bool,
    request: &super::super::CatalogRequest,
) -> Result<Vec<ResultRow>, uqa_sql::SQLError> {
    #[cfg(test)]
    TYPE_PROJECTION_BUILDS.set(TYPE_PROJECTION_BUILDS.get() + 1);
    let catalog_types = builtins::CATALOG_TYPES;
    let mut types = catalog_types
        .iter()
        .cloned()
        .chain(
            catalog_types
                .iter()
                .filter(|(ty, _, _, _)| pg_type_array_oid(ty) != 0)
                .cloned()
                .map(|(ty, _, _, _)| (ColumnType::Array(Box::new(ty)), "A", false, "b")),
        )
        .map(|(ty, category, preferred, kind)| {
            pg_type_catalog_row(
                &ty,
                schema_oid("pg_catalog"),
                kind,
                category,
                preferred,
                0,
                -1,
            )
        })
        .collect::<Vec<_>>();
    types.extend(routine_and_operator_types().map(special_pg_type_catalog_row));
    for domain in super::super::schema::information_schema_domains() {
        let ColumnType::Domain { oid, base, .. } = &domain else {
            unreachable!("information schema type constructor returned a non-domain")
        };
        let (category, type_modifier) = match *oid {
            13_307 => ("N", -1),
            13_310 | 13_312 => ("S", -1),
            13_318 => ("D", 2),
            13_320 => ("S", 7),
            _ => unreachable!("unknown PostgreSQL 18 information schema domain {oid}"),
        };
        types.push(pg_type_catalog_row(
            &domain,
            schema_oid("information_schema"),
            "d",
            category,
            false,
            pg_type_oid(base),
            type_modifier,
        ));
        types.push(pg_type_catalog_row(
            &ColumnType::Array(Box::new(domain)),
            schema_oid("information_schema"),
            "b",
            "A",
            false,
            0,
            -1,
        ));
    }
    for domain in super::super::schema::ag_catalog_domains() {
        let ColumnType::Domain { base, .. } = &domain else {
            unreachable!("ag_catalog type constructor returned a non-domain")
        };
        let category = catalog_types
            .iter()
            .find_map(|(ty, category, _, _)| (ty == base.as_ref()).then_some(*category))
            .expect("AGE domain has a builtin base type");
        types.push(pg_type_catalog_row(
            &domain,
            schema_oid(super::super::schema::AG_CATALOG_SCHEMA),
            "d",
            category,
            false,
            pg_type_oid(base),
            -1,
        ));
        types.push(pg_type_catalog_row(
            &ColumnType::Array(Box::new(domain)),
            schema_oid(super::super::schema::AG_CATALOG_SCHEMA),
            "b",
            "A",
            false,
            0,
            -1,
        ));
    }
    types.extend(super::super::ag_catalog::age_pg_type_rows());
    types.extend(special::metadata().map(special_pg_type_catalog_row));
    for domain in catalog.domains() {
        let ty = domain.column_type();
        let owner = domain.owner.oid;
        let base = &domain.definition.base;
        let mut scalar = base;
        while let ColumnType::Domain { base, .. } = scalar {
            scalar = base;
        }
        let category = types
            .iter()
            .find(|entry| entry.get("oid") == Some(&int_value(pg_type_oid(scalar))))
            .and_then(|entry| entry.get("typcategory"))
            .cloned()
            .unwrap_or_else(|| str_value("U"));
        let mut entry = pg_type_catalog_row(
            &ty,
            namespace_oid(catalog, &domain.identity.schema),
            "d",
            "U",
            false,
            pg_type_oid(base),
            super::super::helpers::type_metadata::pg_type_modifier(base),
        );
        entry.insert("typcategory".into(), category);
        entry.insert("typowner".into(), int_value(owner));
        entry.insert(
            "typnotnull".into(),
            bool_value(domain.definition.not_null.is_some()),
        );
        let (default, node) = match (
            context,
            domain.definition.default.as_ref().filter(|_| {
                with_defaults && request.matches_name("typname", &domain.identity.name)
            }),
        ) {
            (_, Some(uqa_sql::ast::Expr::Literal(Value::Str(text))))
                if matches!(scalar, ColumnType::Base(_)) =>
            {
                (str_value(text.clone()), Value::Null)
            }
            (Some(context), Some(expression)) => {
                let node = uqa_sql::catalog::node_tree::Field::Node(
                    super::super::expression_nodes::default_node(
                        context,
                        catalog,
                        &[],
                        expression,
                        base,
                    )?,
                );
                let text = if request.includes("typdefault") {
                    str_value(super::super::expression_nodes::render(
                        &crate::catalog::context::CatalogContext {
                            catalog,
                            ..*context
                        },
                        &[],
                        &node,
                        false,
                    )?)
                } else {
                    Value::Null
                };
                let node = if request.includes("typdefaultbin") {
                    str_value(node.to_string())
                } else {
                    Value::Null
                };
                (text, node)
            }
            _ => (Value::Null, Value::Null),
        };
        entry.insert("typdefaultbin".into(), node);
        entry.insert("typdefault".into(), default);
        entry.insert(
            "typacl".into(),
            type_acl_value(catalog, domain.usage_acl.as_deref())?,
        );
        types.push(entry);
        let mut array = pg_type_catalog_row(
            &ColumnType::Array(Box::new(ty)),
            namespace_oid(catalog, &domain.identity.schema),
            "b",
            "A",
            false,
            0,
            -1,
        );
        array.insert("typname".into(), str_value(domain.array_type_name()));
        array.insert("typowner".into(), int_value(owner));
        types.push(array);
    }
    types.extend(super::composites::composite_type_rows(catalog)?);
    types.extend(shells::rows(catalog)?);
    types.extend(ranges::type_rows(catalog)?);
    types.extend(super::row_types::relation_type_rows(catalog));
    types.extend(super::languages::language_type_rows(catalog));
    types.extend(super::extensions::extension_type_rows(catalog));
    types.extend(super::descriptors::type_rows(catalog));
    for definition in catalog.enums() {
        let ty = definition.column_type();
        let owner = int_value(definition.owner.oid);
        let namespace = namespace_oid(catalog, &definition.identity.schema);
        let mut entry = pg_type_catalog_row(&ty, namespace, "e", "E", false, 0, -1);
        entry.insert("typowner".into(), owner.clone());
        entry.insert(
            "typacl".into(),
            type_acl_value(catalog, definition.usage_acl.as_deref())?,
        );
        types.push(entry);
        let mut array = pg_type_catalog_row(
            &ColumnType::Array(Box::new(ty)),
            namespace,
            "b",
            "A",
            false,
            0,
            -1,
        );
        array.insert("typname".into(), str_value(definition.array_name.clone()));
        array.insert("typowner".into(), owner);
        types.push(array);
    }
    types.retain(|entry| match entry.get("typname") {
        Some(Value::Str(name)) => request.matches_name("typname", name),
        _ => true,
    });
    types.sort_by_key(|entry| match entry.get("oid") {
        Some(Value::Int(oid)) => *oid,
        _ => i64::MAX,
    });
    Ok(types)
}

/// `typacl`: NULL for the default ACL; array types have none of their own.
pub(super) fn type_acl_value(
    catalog: &CatalogReadView,
    acl: Option<&[uqa_sql::ast::ObjectACLEntry]>,
) -> Result<Value, uqa_sql::SQLError> {
    let Some(acl) = acl else {
        return Ok(Value::Null);
    };
    super::super::helpers::acl::object_acl_array(
        &catalog.snapshot().definitions.roles,
        acl,
        uqa_sql::catalog::security::rights::Privilege::Usage,
        "pg_type.typacl",
    )
}

/// One row per label of every enum, with `PostgreSQL`'s float4 sort position.
pub fn build_pg_enum(catalog: &CatalogReadView) -> Vec<ResultRow> {
    let mut rows = Vec::new();
    for definition in catalog.enums() {
        for label in &definition.labels {
            rows.push(row([
                ("oid", int_value(i64::from(label.oid))),
                ("enumtypid", int_value(i64::from(definition.oid))),
                ("enumsortorder", Value::Float(f64::from(label.sort_order))),
                ("enumlabel", str_value(label.label.clone())),
            ]));
        }
    }
    rows.sort_by_key(|entry| match entry.get("oid") {
        Some(Value::Int(oid)) => *oid,
        _ => i64::MAX,
    });
    rows
}

pub fn build_pg_range() -> Vec<ResultRow> {
    [
        (RangeSubtype::Integer, 1_978, 3_914, 3_922),
        (RangeSubtype::Numeric, 3_125, 0, 3_924),
        (RangeSubtype::Timestamp, 3_128, 0, 3_929),
        (RangeSubtype::TimestampTz, 3_127, 0, 3_930),
        (RangeSubtype::Date, 3_122, 3_915, 3_925),
        (RangeSubtype::BigInteger, 3_124, 3_928, 3_923),
    ]
    .into_iter()
    .map(|(subtype, subtype_opclass, canonical, subtype_diff)| {
        row([
            (
                "rngtypid",
                int_value(pg_type_oid(&ColumnType::Range(subtype))),
            ),
            ("rngsubtype", int_value(pg_type_oid(&subtype.scalar_type()))),
            (
                "rngmultitypid",
                int_value(pg_type_oid(&ColumnType::Multirange(subtype))),
            ),
            ("rngcollation", int_value(0)),
            ("rngsubopc", int_value(subtype_opclass)),
            ("rngcanonical", int_value(canonical)),
            ("rngsubdiff", int_value(subtype_diff)),
        ])
    })
    .collect()
}

struct PgTypeCatalogMetadata<'a> {
    oid: i64,
    name: std::borrow::Cow<'a, str>,
    namespace_oid: i64,
    len: i64,
    by_value: bool,
    kind: &'a str,
    category: &'a str,
    preferred: bool,
    delimiter: &'a str,
    relation_oid: i64,
    subscript: i64,
    element_oid: i64,
    array_oid: i64,
    routines: PgTypeRoutineOids,
    align: &'a str,
    storage: &'a str,
    base_oid: i64,
    type_modifier: i64,
    collation_oid: i64,
}

pub(super) fn pg_type_catalog_row(
    ty: &ColumnType,
    namespace_oid: i64,
    kind: &str,
    category: &str,
    preferred: bool,
    base_oid: i64,
    type_modifier: i64,
) -> ResultRow {
    special_pg_type_catalog_row(PgTypeCatalogMetadata {
        oid: pg_type_oid(ty),
        name: super::super::helpers::information_schema_types::info_udt_name(ty).into(),
        namespace_oid,
        len: pg_type_len(ty),
        by_value: pg_type_by_value(ty),
        kind,
        category,
        preferred,
        delimiter: &uqa_sql::catalog::type_metadata::pg_type_delimiter(ty).to_string(),
        relation_oid: 0,
        subscript: pg_type_subscript_handler(ty),
        element_oid: pg_type_element_oid(ty),
        array_oid: pg_type_array_oid(ty),
        routines: pg_type_routine_oids(ty),
        align: pg_type_align(ty),
        storage: pg_type_storage(ty),
        base_oid,
        type_modifier,
        collation_oid: pg_type_collation_oid(ty),
    })
}

fn special_pg_type_catalog_row(metadata: PgTypeCatalogMetadata<'_>) -> ResultRow {
    row([
        ("oid", int_value(metadata.oid)),
        ("typname", str_value(metadata.name.into_owned())),
        ("typnamespace", int_value(metadata.namespace_oid)),
        ("typowner", int_value(current_user_oid())),
        ("typlen", int_value(metadata.len)),
        ("typbyval", bool_value(metadata.by_value)),
        ("typtype", str_value(metadata.kind)),
        ("typcategory", str_value(metadata.category)),
        ("typispreferred", bool_value(metadata.preferred)),
        ("typisdefined", bool_value(true)),
        ("typdelim", str_value(metadata.delimiter)),
        ("typrelid", int_value(metadata.relation_oid)),
        ("typsubscript", int_value(metadata.subscript)),
        ("typelem", int_value(metadata.element_oid)),
        ("typarray", int_value(metadata.array_oid)),
        ("typinput", int_value(metadata.routines.input)),
        ("typoutput", int_value(metadata.routines.output)),
        ("typreceive", int_value(metadata.routines.receive)),
        ("typsend", int_value(metadata.routines.send)),
        ("typmodin", int_value(metadata.routines.modifier_input)),
        ("typmodout", int_value(metadata.routines.modifier_output)),
        ("typanalyze", int_value(metadata.routines.analyze)),
        ("typalign", str_value(metadata.align)),
        ("typstorage", str_value(metadata.storage)),
        ("typnotnull", bool_value(false)),
        ("typbasetype", int_value(metadata.base_oid)),
        ("typtypmod", int_value(metadata.type_modifier)),
        ("typndims", int_value(0)),
        ("typcollation", int_value(metadata.collation_oid)),
        ("typdefaultbin", Value::Null),
        ("typdefault", Value::Null),
        ("typacl", Value::Null),
    ])
}
