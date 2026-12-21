//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve builtin physical identities through the catalog's existing OID definitions.

use super::{pg_type_array_oid, pg_type_oid, ColumnType, RangeSubtype};

const TYPES: &[(ColumnType, &str)] = &[
    (ColumnType::Boolean, "bool"),
    (ColumnType::Bytea, "bytea"),
    (ColumnType::InternalChar, "char"),
    (ColumnType::Name, "name"),
    (ColumnType::BigInteger, "int8"),
    (ColumnType::SmallInteger, "int2"),
    (ColumnType::Int2Vector, "int2vector"),
    (ColumnType::Integer, "int4"),
    (ColumnType::Regproc, "regproc"),
    (ColumnType::Text, "text"),
    (ColumnType::Oid, "oid"),
    (ColumnType::Xid, "xid"),
    (
        ColumnType::TupleIdentifier,
        crate::catalog::operators::OperandType::Tid.catalog_name(),
    ),
    (
        ColumnType::LogSequenceNumber,
        crate::catalog::operators::OperandType::LogSequenceNumber.catalog_name(),
    ),
    (
        ColumnType::CommandId,
        crate::catalog::operators::OperandType::Cid.catalog_name(),
    ),
    (ColumnType::OidVector, "oidvector"),
    (ColumnType::JSON, "json"),
    (ColumnType::Xml, "xml"),
    (
        ColumnType::TSVector,
        crate::catalog::operators::OperandType::TSVector.catalog_name(),
    ),
    (
        ColumnType::TSQuery,
        crate::catalog::operators::OperandType::TSQuery.catalog_name(),
    ),
    (ColumnType::PgNodeTree, "pg_node_tree"),
    (
        ColumnType::Statistics(crate::ast::StatisticsKind::NDistinct),
        crate::ast::StatisticsKind::NDistinct.type_name(),
    ),
    (
        ColumnType::Statistics(crate::ast::StatisticsKind::Dependencies),
        crate::ast::StatisticsKind::Dependencies.type_name(),
    ),
    (
        ColumnType::Statistics(crate::ast::StatisticsKind::MCV),
        crate::ast::StatisticsKind::MCV.type_name(),
    ),
    (ColumnType::Real, "float4"),
    (ColumnType::DoublePrecision, "float8"),
    (
        ColumnType::JSONPath,
        crate::catalog::operators::OperandType::JSONPath.catalog_name(),
    ),
    (
        ColumnType::Point,
        crate::catalog::operators::OperandType::Point.catalog_name(),
    ),
    (
        ColumnType::Inet,
        crate::catalog::operators::OperandType::Inet.catalog_name(),
    ),
    (ColumnType::ACLItem, "aclitem"),
    (ColumnType::Bpchar, "bpchar"),
    (ColumnType::Varchar(None), "varchar"),
    (ColumnType::Bit(None), "bit"),
    (ColumnType::VarBit(None), "varbit"),
    (ColumnType::Date, "date"),
    (ColumnType::Time, "time"),
    (ColumnType::TimeTz, "timetz"),
    (ColumnType::Timestamp, "timestamp"),
    (ColumnType::TimestampTz, "timestamptz"),
    (ColumnType::Interval, "interval"),
    (
        ColumnType::Numeric {
            precision: None,
            scale: None,
        },
        "numeric",
    ),
    (ColumnType::RefCursor, "refcursor"),
    (ColumnType::Regprocedure, "regprocedure"),
    (ColumnType::Regoper, "regoper"),
    (ColumnType::Regoperator, "regoperator"),
    (ColumnType::Regclass, "regclass"),
    (ColumnType::Regtype, "regtype"),
    (ColumnType::Record, "record"),
    (ColumnType::Void, "void"),
    (ColumnType::AnyArray, "anyarray"),
    (
        ColumnType::Pseudo(crate::ast::ExpressionPseudoType::CString),
        crate::ast::ExpressionPseudoType::CString.name(),
    ),
    (ColumnType::Uuid, "uuid"),
    (ColumnType::JSONB, "jsonb"),
    (ColumnType::Regnamespace, "regnamespace"),
    (ColumnType::Regrole, "regrole"),
    (ColumnType::Regcollation, "regcollation"),
    (ColumnType::Regconfig, "regconfig"),
    (ColumnType::Regdictionary, "regdictionary"),
    (ColumnType::Range(RangeSubtype::Integer), "int4range"),
    (ColumnType::Range(RangeSubtype::Numeric), "numrange"),
    (ColumnType::Range(RangeSubtype::Timestamp), "tsrange"),
    (ColumnType::Range(RangeSubtype::TimestampTz), "tstzrange"),
    (ColumnType::Range(RangeSubtype::Date), "daterange"),
    (ColumnType::Range(RangeSubtype::BigInteger), "int8range"),
    (
        ColumnType::Multirange(RangeSubtype::Integer),
        "int4multirange",
    ),
    (
        ColumnType::Multirange(RangeSubtype::Numeric),
        "nummultirange",
    ),
    (
        ColumnType::Multirange(RangeSubtype::Timestamp),
        "tsmultirange",
    ),
    (
        ColumnType::Multirange(RangeSubtype::TimestampTz),
        "tstzmultirange",
    ),
    (ColumnType::Multirange(RangeSubtype::Date), "datemultirange"),
    (
        ColumnType::Multirange(RangeSubtype::BigInteger),
        "int8multirange",
    ),
    (ColumnType::Vector(0), "vector"),
    (ColumnType::Tensor(0), "tensor"),
];

#[cfg(test)]
#[test]
fn builtin_name_occupancy_matches_scalar_array_and_pseudo_type_declarations() {
    let mut declared = std::collections::HashSet::new();
    for (ty, name) in TYPES {
        declared.insert((*name).to_owned());
        if pg_type_array_oid(ty) != 0 {
            declared.insert(pg_type_name(&ColumnType::Array(Box::new(ty.clone()))));
        }
    }
    let pseudo_names = super::P::ALL.into_iter().map(super::P::name).chain(
        super::RoutinePseudoType::SPECIAL
            .iter()
            .map(|(_, name, _)| *name),
    );
    declared.extend(pseudo_names.clone().map(str::to_owned));
    let names = TYPES
        .iter()
        .map(|(_, name)| *name)
        .chain(pseudo_names)
        .chain([
            "integer",
            "boolean",
            "double precision",
            "timestamp with time zone",
            "unknown",
            "cstring",
            "tid",
            "pg_lsn",
            "money",
            "inet",
            "fdw_handler",
            "anyelement",
            "",
            "a\"b",
            "a.b",
            "가나다",
            "not_a_type",
        ]);
    for name in names {
        for candidate in [
            name.to_owned(),
            format!("_{name}"),
            name.to_uppercase(),
            format!("{name} "),
        ] {
            assert_eq!(
                super::builtin_catalog_type_name_exists(&candidate),
                declared.contains(&candidate),
                "{candidate:?}"
            );
        }
    }
}

/// The builtin scalar type with this physical OID, without a declaration's typmod.
pub fn builtin_scalar_type(oid: u32) -> Option<&'static ColumnType> {
    TYPES
        .iter()
        .find(|(ty, _)| pg_type_oid(ty) == i64::from(oid))
        .map(|(ty, _)| ty)
}

/// Resolve an actual builtin catalog identifier, rather than a SQL keyword alias.
pub fn builtin_scalar_type_by_name(name: &str) -> Option<&'static ColumnType> {
    TYPES
        .iter()
        .find(|(_, candidate)| *candidate == name)
        .map(|(ty, _)| ty)
}

/// Resolve a generated catalog array name to the scalar declaration that owns its array OID.
pub(crate) fn builtin_array_element_by_name(name: &str) -> Option<&'static ColumnType> {
    let element = builtin_scalar_type_by_name(name.strip_prefix('_')?)?;
    (pg_type_array_oid(element) != 0).then_some(element)
}

/// The catalog's local name for an implemented builtin type, independent of its modifiers.
pub fn builtin_type_name(ty: &ColumnType) -> Option<&'static str> {
    if let ColumnType::Pseudo(pseudo) = ty {
        return Some(pseudo.name());
    }
    if matches!(
        ty,
        ColumnType::Named(_)
            | ColumnType::Array(_)
            | ColumnType::Domain { .. }
            | ColumnType::Enum(_)
            | ColumnType::Composite(_)
            | ColumnType::DeclaredRange(_)
            | ColumnType::DeclaredMultirange(_)
    ) {
        return None;
    }
    TYPES
        .iter()
        .find(|(candidate, _)| pg_type_oid(candidate) == pg_type_oid(ty))
        .map(|(_, name)| *name)
}

/// The local `pg_type.typname`, retaining user names and the shared array identity.
pub fn pg_type_name(ty: &ColumnType) -> String {
    match ty {
        ColumnType::Named(name) => {
            unreachable!("unresolved declaration type {name} reached catalog projection")
        }
        ColumnType::Domain { name, .. } => name.clone(),
        ColumnType::Base(reference) => reference.name.clone(),
        ColumnType::Shell(reference) => reference.name.clone(),
        ColumnType::Enum(reference) => reference.name.clone(),
        ColumnType::Composite(reference) => reference.name.clone(),
        ColumnType::DeclaredRange(reference) | ColumnType::DeclaredMultirange(reference) => {
            reference.name.clone()
        }
        ColumnType::Array(element) => match element.as_ref() {
            ColumnType::Array(_) => pg_type_name(element),
            element => format!("_{}", pg_type_name(element)),
        },
        _ => builtin_type_name(ty)
            .expect("implemented builtin type has a catalog name")
            .into(),
    }
}

/// The element declaration of a builtin SQL array, identified by the array's OID.
pub fn builtin_array_element(oid: u32) -> Option<&'static ColumnType> {
    (oid != 0)
        .then(|| {
            TYPES
                .iter()
                .find(|(ty, _)| pg_type_array_oid(ty) == i64::from(oid))
                .map(|(ty, _)| ty)
        })
        .flatten()
}
