//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Static `PostgreSQL` type metadata and routine OID policy.

use crate::ast::{ColumnType, RangeSubtype};
use crate::canonical_routine_type_name;
use crate::SQLError;

use super::{oids::stable_oid, operators::OperandType};

/// The invalid, bootstrap and frozen transaction IDs precede normal `PostgreSQL` XIDs.
pub const FIRST_TRANSACTION_XID: u32 = 3;

pub(super) const REGCONFIG_IO: PgTypeRoutineOids = PgTypeRoutineOids::new(3736, 3737, 3738, 3739);
pub(super) const REGCONFIG_OID: i64 = 3734;
pub(super) const REGDICTIONARY_IO: PgTypeRoutineOids =
    PgTypeRoutineOids::new(3771, 3772, 3773, 3774);
pub(super) const REGDICTIONARY_OID: i64 = 3769;

pub(super) const NAME_ARRAY_OID: i64 = 1003;
pub(super) const NODE_TREE_OID: i64 = 194;
pub(super) const INT2_VECTOR_OID: i64 = 22;
mod builtins;
mod production;
pub(crate) use builtins::builtin_array_element_by_name;
pub use builtins::{
    builtin_array_element, builtin_scalar_type, builtin_scalar_type_by_name, builtin_type_name,
    pg_type_name,
};
pub use production::routine_type_oid_with_control;

/// Whether an exact identifier occupies the built-in `pg_catalog` type namespace, including generated array names. Modifier validation remains separate from name occupancy.
pub fn builtin_catalog_type_name_exists(name: &str) -> bool {
    builtin_scalar_type_by_name(name).is_some()
        || builtin_array_element_by_name(name).is_some()
        || P::from_name(name).is_some()
        || routine_pseudo_type_oid(name).is_some()
}

/// Polymorphic catalog input for operators on an already resolved, non-domain type.
pub(crate) const fn polymorphic_operator_input(ty: &ColumnType) -> Option<ColumnType> {
    match ty {
        ColumnType::Array(_) | ColumnType::Int2Vector | ColumnType::OidVector => {
            Some(ColumnType::AnyArray)
        }
        ColumnType::Enum(_) => Some(ColumnType::Pseudo(P::AnyEnum)),
        ColumnType::Range(_) | ColumnType::DeclaredRange(_) => {
            Some(ColumnType::Pseudo(P::AnyRange))
        }
        ColumnType::Multirange(_) | ColumnType::DeclaredMultirange(_) => {
            Some(ColumnType::Pseudo(P::AnyMultiRange))
        }
        _ => None,
    }
}

pub fn catalog_type_name(oid: i64) -> &'static str {
    match oid {
        16 => "boolean",
        17 => "bytea",
        20 => "bigint",
        21 => "smallint",
        23 => "integer",
        25 => "text",
        id if id == OperandType::Xid as i64 => OperandType::Xid.catalog_name(),
        id if id == OperandType::Cid as i64 => OperandType::Cid.catalog_name(),
        114 => "json",
        142 => "xml",
        701 => "double precision",
        id if id == P::Unknown as i64 => P::Unknown.name(),
        1184 => "timestamp with time zone",
        1186 => "interval",
        1560 => "bit",
        1561 => "bit[]",
        1562 => "bit varying",
        1563 => "bit varying[]",
        1700 => "numeric",
        2249 => "record",
        2277 => "anyarray",
        2950 => "uuid",
        3115 => "fdw_handler",
        269 => "table_am_handler",
        325 => "index_am_handler",
        3802 => "jsonb",
        24 => "regproc",
        2202 => "regprocedure",
        2205 => "regclass",
        2206 => "regtype",
        4191 => "regcollation",
        REGCONFIG_OID => "regconfig",
        REGDICTIONARY_OID => "regdictionary",
        4089 => "regnamespace",
        4096 => "regrole",
        _ => u32::try_from(oid)
            .ok()
            .and_then(builtin_scalar_type)
            .and_then(builtin_type_name)
            .unwrap_or("USER-DEFINED"),
    }
}

pub fn catalog_regtype_name(oid: i64) -> Option<&'static str> {
    match oid {
        24 => Some("regproc"),
        2202 => Some("regprocedure"),
        2205 => Some("regclass"),
        2206 => Some("regtype"),
        4191 => Some("regcollation"),
        REGCONFIG_OID => Some("regconfig"),
        REGDICTIONARY_OID => Some("regdictionary"),
        4089 => Some("regnamespace"),
        4096 => Some("regrole"),
        _ => None,
    }
}

pub fn pg_type_oid(ty: &ColumnType) -> i64 {
    match ty {
        ColumnType::Base(reference) => i64::from(reference.oid),
        ColumnType::Shell(reference) => i64::from(reference.oid),
        ColumnType::Named(name) => {
            unreachable!("unresolved declaration type {name} reached catalog projection")
        }
        ColumnType::SmallInteger => 21,
        ColumnType::Integer => 23,
        ColumnType::BigInteger => 20,
        ColumnType::Oid => 26,
        ColumnType::Xid => OperandType::Xid as i64,
        ColumnType::CommandId => OperandType::Cid as i64,
        ColumnType::TupleIdentifier => OperandType::Tid as i64,
        ColumnType::LogSequenceNumber => OperandType::LogSequenceNumber as i64,
        ColumnType::Boolean => 16,
        ColumnType::Void => VOID_OID,
        ColumnType::Text => 25,
        ColumnType::RefCursor => 1790,
        ColumnType::Name => 19,
        ColumnType::Inet => OperandType::Inet as i64,
        ColumnType::Point => OperandType::Point as i64,
        ColumnType::JSONPath => OperandType::JSONPath as i64,
        ColumnType::Uuid => 2950,
        ColumnType::Varchar(_) => 1043,
        ColumnType::Bpchar | ColumnType::Character(_) => 1042,
        ColumnType::Real => 700,
        ColumnType::DoublePrecision => 701,
        ColumnType::Numeric { .. } => 1700,
        ColumnType::JSON => 114,
        ColumnType::Xml => 142,
        ColumnType::TSVector => OperandType::TSVector as i64,
        ColumnType::TSQuery => OperandType::TSQuery as i64,
        ColumnType::JSONB => 3802,
        ColumnType::Bytea => 17,
        ColumnType::Bit(_) => 1560,
        ColumnType::VarBit(_) => 1562,
        ColumnType::InternalChar => 18,
        ColumnType::Regproc => 24,
        ColumnType::Regprocedure => 2202,
        ColumnType::Regoper => 2203,
        ColumnType::Regoperator => 2204,
        ColumnType::Regclass => 2205,
        ColumnType::Regcollation => 4191,
        ColumnType::Regconfig => REGCONFIG_OID,
        ColumnType::Regdictionary => REGDICTIONARY_OID,
        ColumnType::Regnamespace => 4089,
        ColumnType::Regrole => 4096,
        ColumnType::Regtype => 2206,
        ColumnType::PgNodeTree => NODE_TREE_OID,
        ColumnType::Statistics(kind) => kind.type_oid(),
        ColumnType::ACLItem => 1033,
        ColumnType::Int2Vector => INT2_VECTOR_OID,
        ColumnType::OidVector => 30,
        ColumnType::AnyArray => 2277,
        ColumnType::Pseudo(pseudo) => i64::from(*pseudo as u32),
        ColumnType::Record => 2249,
        ColumnType::Range(subtype) => match subtype {
            RangeSubtype::Integer => 3904,
            RangeSubtype::Numeric => 3906,
            RangeSubtype::Timestamp => 3908,
            RangeSubtype::TimestampTz => 3910,
            RangeSubtype::Date => 3912,
            RangeSubtype::BigInteger => 3926,
        },
        ColumnType::Multirange(subtype) => match subtype {
            RangeSubtype::Integer => 4451,
            RangeSubtype::Numeric => 4532,
            RangeSubtype::Timestamp => 4533,
            RangeSubtype::TimestampTz => 4534,
            RangeSubtype::Date => 4535,
            RangeSubtype::BigInteger => 4536,
        },
        ColumnType::Array(element) => {
            let mut element = element.as_ref();
            while let ColumnType::Array(inner) = element {
                element = inner;
            }
            pg_type_array_oid(element)
        }
        ColumnType::Date => 1082,
        ColumnType::Time | ColumnType::TimePrecision(_) => 1083,
        ColumnType::TimeTz | ColumnType::TimeTzPrecision(_) => 1266,
        ColumnType::Timestamp | ColumnType::TimestampPrecision(_) => 1114,
        ColumnType::TimestampTz | ColumnType::TimestampTzPrecision(_) => 1184,
        ColumnType::Interval | ColumnType::IntervalWithFields { .. } => 1186,
        ColumnType::Vector(_) => 380_000,
        ColumnType::Tensor(_) => 380_001,
        ColumnType::Domain { oid, .. } => i64::from(*oid),
        ColumnType::Enum(reference) => i64::from(reference.oid),
        ColumnType::Composite(reference) => i64::from(reference.oid),
        ColumnType::DeclaredRange(reference) | ColumnType::DeclaredMultirange(reference) => {
            i64::from(reference.oid)
        }
    }
}

use crate::ast::ExpressionPseudoType as P;

/// Signature types represented only by a catalog identity, including
/// handlers that have no SQL expression carrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RoutinePseudoType {
    Record,
    AnyArray,
    Void,
    Internal,
    ForeignHandler,
    TableHandler,
    IndexHandler,
    Expression(P),
}

pub(crate) const VOID_OID: i64 = 2278;
pub(crate) const INTERNAL_OID: i64 = 2281;

impl RoutinePseudoType {
    const SPECIAL: &[(Self, &str, i64)] = &[
        (
            Self::Record,
            super::operators::OperandType::Record.catalog_name(),
            super::operators::OperandType::Record as i64,
        ),
        (
            Self::AnyArray,
            super::operators::OperandType::AnyArray.catalog_name(),
            super::operators::OperandType::AnyArray as i64,
        ),
        (Self::Void, "void", VOID_OID),
        (Self::Internal, "internal", INTERNAL_OID),
        (Self::ForeignHandler, "fdw_handler", 3115),
        (Self::TableHandler, "table_am_handler", 269),
        (Self::IndexHandler, "index_am_handler", 325),
    ];

    fn entries() -> impl Iterator<Item = (Self, &'static str, i64)> {
        Self::SPECIAL.iter().copied().chain(
            P::ALL
                .into_iter()
                .filter(|p| *p != P::Unknown)
                .map(|p| (Self::Expression(p), p.name(), p as i64)),
        )
    }

    pub(crate) fn resolve(name: &str) -> Option<Self> {
        Self::entries().find_map(|(kind, spelling, _)| (name == spelling).then_some(kind))
    }
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Expression(p) => p.name(),
            special => {
                Self::SPECIAL
                    .iter()
                    .find(|(kind, _, _)| *kind == special)
                    .expect("catalog signature identity")
                    .1
            }
        }
    }
    pub(crate) fn family(self) -> Option<crate::type_resolution::RoutinePolymorphicFamily> {
        let ty = match self {
            Self::AnyArray => ColumnType::AnyArray,
            Self::Expression(p) => ColumnType::Pseudo(p),
            _ => return None,
        };
        crate::type_resolution::RoutinePolymorphicType::from_column_type(&ty)
            .map(crate::type_resolution::RoutinePolymorphicType::family)
    }
}

/// The declared pseudo-type spelling for a `PostgreSQL` catalog routine signature.
#[must_use]
pub fn routine_pseudo_type_name(oid: i64) -> Option<&'static str> {
    RoutinePseudoType::entries().find_map(|(_, name, candidate)| (candidate == oid).then_some(name))
}

/// Name and native representation of a routine's declared type. Bootstrap declarations may reference a catalog type even when it has no native scalar implementation.
pub(crate) fn routine_declared_type(
    oid: i64,
    user_type: impl FnOnce(u32) -> Option<ColumnType>,
) -> Result<(String, Option<ColumnType>), SQLError> {
    if let Some(name) = routine_pseudo_type_name(oid) {
        return Ok((name.into(), None));
    }
    let oid =
        u32::try_from(oid).map_err(|_| SQLError::Internal("invalid routine type OID".into()))?;
    let mut ty = builtin_routine_type_with_control(
        oid,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?
    .map(|ty| ty.into_uncontrolled().expect("uncontrolled catalog type"))
    .or_else(|| user_type(oid))
    .ok_or_else(|| SQLError::Internal(format!("unknown routine type OID {oid}")))?;
    if let ColumnType::Named(name) = &mut ty {
        return Ok((std::mem::take(name), None));
    }
    Ok((ty.catalog_name(), Some(ty)))
}

/// Read a bootstrap signature type by identity, admitting any array or catalog-name storage to the caller's budget.
pub(crate) fn builtin_routine_type_with_control(
    oid: u32,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<uqa_core::memory::Produced<ColumnType>>, SQLError> {
    let ty = if let Some(ty) = builtin_scalar_type(oid) {
        ty.clone_with_control(control)?
    } else if let Some(pseudo) = crate::ast::ExpressionPseudoType::from_oid(oid) {
        control.finish(ColumnType::Pseudo(pseudo), control.empty_reservation())?
    } else if let Some(element) = builtin_array_element(oid) {
        ColumnType::array_with_control(element.clone_with_control(control)?, control)?
    } else {
        let Some(name) = routine_pseudo_type_name(i64::from(oid)).or_else(|| {
            super::operators::OperandType::from_oid(oid)
                .filter(|ty| *ty != super::operators::OperandType::Absent)
                .map(super::operators::OperandType::catalog_name)
        }) else {
            return Ok(None);
        };
        let (name, memory) = control.copy_text(name)?.into_parts();
        control.finish(ColumnType::Named(name), memory)?
    };
    Ok(Some(ty))
}

/// Resolve an already canonical pseudo-type catalog name without constructing a declaration.
pub fn routine_pseudo_type_oid(name: &str) -> Option<i64> {
    RoutinePseudoType::entries().find_map(|(_, candidate, oid)| (candidate == name).then_some(oid))
}

pub fn routine_type_oid(type_name: &str) -> i64 {
    routine_type_oid_with_control(
        type_name,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .expect("ordinary routine type identity observation")
}

/// Resolve one level of a canonical variadic parameter declaration. The catalog
/// signature, call mapper and restored declaration all use this selection.
pub(crate) fn variadic_element_name(canonical: &str) -> Option<&str> {
    if let Some(element) = canonical.strip_suffix("[]") {
        return Some(element);
    }
    match RoutinePseudoType::resolve(canonical) {
        Some(RoutinePseudoType::AnyArray) => Some(P::AnyElement.name()),
        Some(RoutinePseudoType::Expression(P::AnyCompatibleArray)) => Some(P::AnyCompatible.name()),
        Some(RoutinePseudoType::Expression(P::Any)) => Some(P::Any.name()),
        _ => match builtin_scalar_type_by_name(canonical) {
            Some(ColumnType::Int2Vector) => Some(OperandType::Int2.catalog_name()),
            Some(ColumnType::OidVector) => Some(OperandType::Oid.catalog_name()),
            _ => None,
        },
    }
}

pub fn routine_variadic_element_oid(type_name: &str) -> Result<i64, SQLError> {
    let canonical = canonical_routine_type_name(type_name);
    let element = variadic_element_name(&canonical).ok_or_else(|| {
        SQLError::Internal(format!(
            "VARIADIC routine parameter `{type_name}` is not an array"
        ))
    })?;
    Ok(routine_type_oid(element.trim_end_matches("[]")))
}

#[cfg(test)]
mod routine_type_oid_tests {
    use super::{routine_pseudo_type_name, routine_type_oid, routine_variadic_element_oid};

    #[test]
    fn scalar_element_metadata_selects_the_subscript_handler() {
        use super::{
            pg_type_subscript_handler, ColumnType, ARRAY_SUBSCRIPT_HANDLER,
            JSONB_SUBSCRIPT_HANDLER, RAW_ARRAY_SUBSCRIPT_HANDLER,
        };
        for (ty, handler) in [
            (ColumnType::Point, RAW_ARRAY_SUBSCRIPT_HANDLER),
            (ColumnType::Name, RAW_ARRAY_SUBSCRIPT_HANDLER),
            (ColumnType::JSONB, JSONB_SUBSCRIPT_HANDLER),
            (ColumnType::Int2Vector, ARRAY_SUBSCRIPT_HANDLER),
            (ColumnType::DoublePrecision, 0),
        ] {
            assert_eq!(pg_type_subscript_handler(&ty), handler);
        }
    }

    #[test]
    fn postgresql_18_routine_pseudo_type_oids_are_exact() {
        for (type_name, oid) in [
            ("record", 2249),
            ("cstring", 2275),
            ("any", 2276),
            ("anyarray", 2277),
            ("void", 2278),
            ("trigger", 2279),
            ("internal", 2281),
            ("anyelement", 2283),
            ("anynonarray", 2776),
            ("anyenum", 3500),
            ("anyrange", 3831),
            ("event_trigger", 3838),
            ("anymultirange", 4537),
            ("anycompatiblemultirange", 4538),
            ("anycompatible", 5077),
            ("anycompatiblearray", 5078),
            ("anycompatiblenonarray", 5079),
            ("anycompatiblerange", 5080),
        ] {
            assert_eq!(routine_type_oid(type_name), oid, "{type_name}");
            assert_eq!(routine_pseudo_type_name(oid), Some(type_name));
        }
    }

    #[test]
    fn postgresql_18_variadic_element_oids_are_exact() {
        for (type_name, oid) in [
            ("integer[]", 23),
            ("integer[][]", 23),
            ("anyarray", 2283),
            ("anycompatiblearray", 5077),
            ("int2vector", 21),
            ("oidvector", 26),
        ] {
            assert_eq!(
                routine_variadic_element_oid(type_name).unwrap(),
                oid,
                "{type_name}"
            );
        }
        assert!(routine_variadic_element_oid("integer").is_err());
    }
}

pub fn pg_type_len(ty: &ColumnType) -> i64 {
    match ty {
        ColumnType::Base(reference) => i64::from(reference.metadata.layout.length),
        ColumnType::Named(name) => {
            unreachable!("unresolved declaration type {name} reached catalog projection")
        }
        ColumnType::Pseudo(P::Unknown | P::CString) => -2,
        ColumnType::Pseudo(
            P::AnyRange
            | P::AnyMultiRange
            | P::AnyCompatibleArray
            | P::AnyCompatibleRange
            | P::AnyCompatibleMultiRange,
        ) => -1,
        ColumnType::Pseudo(_) => 4,
        ColumnType::SmallInteger => 2,
        ColumnType::TupleIdentifier => {
            i64::try_from(std::mem::size_of::<uqa_core::TupleIdentifierBytes>())
                .expect("tuple identifier storage width fits pg_type.typlen")
        }
        ColumnType::Void
        | ColumnType::Integer
        | ColumnType::Oid
        | ColumnType::Xid
        | ColumnType::CommandId
        | ColumnType::Regproc
        | ColumnType::Regprocedure
        | ColumnType::Regoper
        | ColumnType::Regoperator
        | ColumnType::Regclass
        | ColumnType::Regcollation
        | ColumnType::Regconfig
        | ColumnType::Regdictionary
        | ColumnType::Regnamespace
        | ColumnType::Regrole
        | ColumnType::Regtype
        | ColumnType::Shell(_)
        | ColumnType::Enum(_) => 4,
        ColumnType::BigInteger | ColumnType::LogSequenceNumber => 8,
        ColumnType::Boolean | ColumnType::InternalChar => 1,
        ColumnType::Name => i64::try_from(crate::catalog::name::STORAGE_BYTES)
            .expect("name storage width fits pg_type.typlen"),
        ColumnType::Uuid
        | ColumnType::Point
        | ColumnType::Interval
        | ColumnType::IntervalWithFields { .. }
        | ColumnType::ACLItem => 16,
        ColumnType::Real => 4,
        ColumnType::DoublePrecision
        | ColumnType::Timestamp
        | ColumnType::TimestampPrecision(_)
        | ColumnType::TimestampTz
        | ColumnType::TimestampTzPrecision(_) => 8,
        ColumnType::Date => 4,
        ColumnType::Time | ColumnType::TimePrecision(_) => 8,
        ColumnType::TimeTz | ColumnType::TimeTzPrecision(_) => 12,
        ColumnType::Domain { base, .. } => pg_type_len(base),
        _ => -1,
    }
}

pub fn pg_type_by_value(ty: &ColumnType) -> bool {
    if let ColumnType::Base(reference) = ty {
        return reference.metadata.layout.by_value;
    }
    if matches!(ty, ColumnType::Pseudo(_)) {
        return pg_type_len(ty) == 4;
    }
    matches!(
        ty,
        ColumnType::SmallInteger
            | ColumnType::Integer
            | ColumnType::BigInteger
            | ColumnType::LogSequenceNumber
            | ColumnType::Oid
            | ColumnType::Xid
            | ColumnType::CommandId
            | ColumnType::Boolean
            | ColumnType::InternalChar
            | ColumnType::Regproc
            | ColumnType::Regprocedure
            | ColumnType::Regoper
            | ColumnType::Regoperator
            | ColumnType::Regclass
            | ColumnType::Regcollation
            | ColumnType::Regconfig
            | ColumnType::Regdictionary
            | ColumnType::Regnamespace
            | ColumnType::Regrole
            | ColumnType::Regtype
            | ColumnType::Real
            | ColumnType::DoublePrecision
            | ColumnType::Date
            | ColumnType::Time
            | ColumnType::TimePrecision(_)
            | ColumnType::Timestamp
            | ColumnType::TimestampPrecision(_)
            | ColumnType::TimestampTz
            | ColumnType::TimestampTzPrecision(_)
            | ColumnType::Shell(_)
            | ColumnType::Enum(_)
    ) || matches!(ty, ColumnType::Domain { base, .. } if pg_type_by_value(base))
}

pub fn pg_type_align(ty: &ColumnType) -> &'static str {
    match ty {
        ColumnType::Base(reference) => reference.metadata.layout.alignment.catalog_name(),
        ColumnType::Pseudo(P::Unknown | P::CString) => "c",
        ColumnType::Pseudo(_) if pg_type_len(ty) == -1 => "d",

        ColumnType::DeclaredRange(reference) | ColumnType::DeclaredMultirange(reference) => {
            reference.alignment.catalog_name()
        }
        ColumnType::Named(name) => {
            unreachable!("unresolved declaration type {name} reached catalog projection")
        }
        ColumnType::Boolean | ColumnType::InternalChar | ColumnType::Name | ColumnType::Uuid => "c",
        ColumnType::SmallInteger | ColumnType::TupleIdentifier => "s",
        ColumnType::BigInteger
        | ColumnType::LogSequenceNumber
        | ColumnType::Point
        | ColumnType::DoublePrecision
        | ColumnType::ACLItem
        | ColumnType::AnyArray
        | ColumnType::Time
        | ColumnType::TimePrecision(_)
        | ColumnType::TimeTz
        | ColumnType::TimeTzPrecision(_)
        | ColumnType::Timestamp
        | ColumnType::TimestampPrecision(_)
        | ColumnType::TimestampTz
        | ColumnType::TimestampTzPrecision(_)
        | ColumnType::Interval
        | ColumnType::IntervalWithFields { .. }
        | ColumnType::Record
        | ColumnType::Composite(_)
        | ColumnType::Range(
            RangeSubtype::BigInteger | RangeSubtype::Timestamp | RangeSubtype::TimestampTz,
        )
        | ColumnType::Multirange(
            RangeSubtype::BigInteger | RangeSubtype::Timestamp | RangeSubtype::TimestampTz,
        ) => "d",
        ColumnType::Array(element) => pg_array_align(pg_type_align(element)),
        ColumnType::Domain { base, .. } => pg_type_align(base),
        _ => "i",
    }
}

/// A standard array uses integer alignment, or double alignment when required by its element.
pub fn pg_array_align(element_alignment: &str) -> &'static str {
    if element_alignment == "d" {
        "d"
    } else {
        "i"
    }
}

pub fn pg_type_storage(ty: &ColumnType) -> &'static str {
    match ty {
        ColumnType::Base(reference) => reference.metadata.layout.storage.catalog_name(),
        ColumnType::Pseudo(_) if pg_type_len(ty) == -1 => "x",

        ColumnType::Named(name) => {
            unreachable!("unresolved declaration type {name} reached catalog projection")
        }
        ColumnType::Numeric { .. } | ColumnType::Inet => "m",
        ColumnType::Text
        | ColumnType::RefCursor
        | ColumnType::Varchar(_)
        | ColumnType::Bpchar
        | ColumnType::Character(_)
        | ColumnType::JSON
        | ColumnType::Xml
        | ColumnType::JSONB
        | ColumnType::JSONPath
        | ColumnType::Bytea
        | ColumnType::Bit(_)
        | ColumnType::VarBit(_)
        | ColumnType::PgNodeTree
        | ColumnType::TSVector
        | ColumnType::Statistics(_)
        | ColumnType::AnyArray
        | ColumnType::Array(_)
        | ColumnType::Range(_)
        | ColumnType::Multirange(_)
        | ColumnType::DeclaredRange(_)
        | ColumnType::DeclaredMultirange(_)
        | ColumnType::Vector(_)
        | ColumnType::Tensor(_)
        | ColumnType::Record
        | ColumnType::Composite(_) => "x",
        ColumnType::Domain { base, .. } => pg_type_storage(base),
        _ => "p",
    }
}

pub(crate) const SMALL_INTEGER_ARRAY_OID: i64 = 1005;
pub(crate) const INTEGER_ARRAY_OID: i64 = 1007;

pub fn pg_type_array_oid(ty: &ColumnType) -> i64 {
    match ty {
        ColumnType::Named(name) => {
            unreachable!("unresolved declaration type {name} reached catalog projection")
        }
        ColumnType::SmallInteger => SMALL_INTEGER_ARRAY_OID,
        ColumnType::Integer => INTEGER_ARRAY_OID,
        ColumnType::BigInteger => 1016,
        ColumnType::Oid => 1028,
        ColumnType::Xid => 1011,
        ColumnType::CommandId => 1012,
        ColumnType::TupleIdentifier => 1010,
        ColumnType::LogSequenceNumber => 3221,
        ColumnType::Boolean => super::operators::OperandType::BoolArray as i64,
        ColumnType::Void => 0,
        ColumnType::Text => super::operators::OperandType::TextArray as i64,
        ColumnType::RefCursor => 2201,
        ColumnType::Name => NAME_ARRAY_OID,
        ColumnType::Inet => 1041,
        ColumnType::Point => 1017,
        ColumnType::JSONPath => 4073,
        ColumnType::Uuid => 2951,
        ColumnType::Varchar(_) => 1015,
        ColumnType::Bpchar | ColumnType::Character(_) => 1014,
        ColumnType::Real => 1021,
        ColumnType::DoublePrecision => 1022,
        ColumnType::Numeric { .. } => 1231,
        ColumnType::JSON => 199,
        ColumnType::Xml => 143,
        ColumnType::TSVector => 3643,
        ColumnType::TSQuery => 3645,
        ColumnType::JSONB => 3807,
        ColumnType::Bytea => 1001,
        ColumnType::Bit(_) => 1561,
        ColumnType::VarBit(_) => 1563,
        ColumnType::InternalChar => 1002,
        ColumnType::Regproc => 1008,
        ColumnType::Regprocedure => 2207,
        ColumnType::Regoper => 2208,
        ColumnType::Regoperator => 2209,
        ColumnType::Regclass => 2210,
        ColumnType::Regcollation => 4192,
        ColumnType::Regconfig => 3735,
        ColumnType::Regdictionary => 3770,
        ColumnType::Regnamespace => 4090,
        ColumnType::Regrole => 4097,
        ColumnType::Regtype => 2211,
        ColumnType::PgNodeTree | ColumnType::Statistics(_) => 0,
        ColumnType::ACLItem => 1034,
        ColumnType::Int2Vector => 1006,
        ColumnType::OidVector => 1013,
        ColumnType::Pseudo(P::CString) => 1263,
        ColumnType::AnyArray | ColumnType::Pseudo(_) => 0,
        ColumnType::Record => 2287,
        ColumnType::Date => 1182,
        ColumnType::Time | ColumnType::TimePrecision(_) => 1183,
        ColumnType::TimeTz | ColumnType::TimeTzPrecision(_) => 1270,
        ColumnType::Timestamp | ColumnType::TimestampPrecision(_) => 1115,
        ColumnType::TimestampTz | ColumnType::TimestampTzPrecision(_) => 1185,
        ColumnType::Interval | ColumnType::IntervalWithFields { .. } => 1187,
        ColumnType::Vector(_) => 380_002,
        ColumnType::Tensor(_) => 380_003,
        ColumnType::Domain { oid, array_oid, .. } => pg_domain_array_oid(*oid, *array_oid),
        ColumnType::Shell(_) => 0,
        ColumnType::Base(reference) => i64::from(reference.metadata.array_oid),
        ColumnType::Enum(reference) => i64::from(reference.array_oid),
        ColumnType::DeclaredRange(reference) | ColumnType::DeclaredMultirange(reference) => {
            i64::from(reference.array_oid)
        }
        ColumnType::Composite(reference) => i64::from(reference.array_oid),
        ColumnType::Range(subtype) => match subtype {
            RangeSubtype::Integer => 3905,
            RangeSubtype::Numeric => 3907,
            RangeSubtype::Timestamp => 3909,
            RangeSubtype::TimestampTz => 3911,
            RangeSubtype::Date => 3913,
            RangeSubtype::BigInteger => 3927,
        },
        ColumnType::Multirange(subtype) => match subtype {
            RangeSubtype::Integer => 6150,
            RangeSubtype::Numeric => 6151,
            RangeSubtype::Timestamp => 6152,
            RangeSubtype::TimestampTz => 6153,
            RangeSubtype::Date => 6155,
            RangeSubtype::BigInteger => 6157,
        },
        ColumnType::Array(_) => 0,
    }
}

/// The OID of a domain's generated array type: the recorded one, or for a domain created before array OIDs were recorded, the one derived from its OID.
pub fn pg_domain_array_oid(domain_oid: u32, array_oid: Option<u32>) -> i64 {
    array_oid.map_or_else(
        || super::oids::stable_numeric_oid("domain_array", domain_oid),
        i64::from,
    )
}

pub fn pg_type_element_oid(ty: &ColumnType) -> i64 {
    match ty {
        ColumnType::Base(reference) => i64::from(reference.metadata.hooks.element),
        ColumnType::Named(name) => {
            unreachable!("unresolved declaration type {name} reached catalog projection")
        }
        ColumnType::Name => 18,
        ColumnType::Point => pg_type_oid(&ColumnType::DoublePrecision),
        ColumnType::Int2Vector => 21,
        ColumnType::OidVector => 26,
        ColumnType::Array(_) => pg_type_oid(ty.array_element_type().expect("array element")),
        _ => 0,
    }
}

pub fn pg_type_collation_oid(ty: &ColumnType) -> i64 {
    type_collation_steps(ty)
        .flatten()
        .next()
        .expect("a type has a collation OID")
}

/// Metadata for a ROW expression or bound record parameter. An unresolved literal has the catalog's unknown type. A field can override its type's default collation, including with an indeterminate selection.
pub fn record_field_type(
    ty: Option<&ColumnType>,
    collation_oid: Option<u32>,
) -> uqa_core::RecordFieldType {
    let ty = ty.unwrap_or(const { &ColumnType::Pseudo(P::Unknown) });
    uqa_core::RecordFieldType {
        oid: pg_type_oid(ty) as u32,
        type_modifier: pg_type_modifier(ty) as i32,
        collation_oid: Some(collation_oid.unwrap_or_else(|| pg_type_collation_oid(ty) as u32)),
    }
}

fn pseudo_routine_oids(pseudo: P) -> PgTypeRoutineOids {
    match pseudo {
        P::Unknown => PgTypeRoutineOids::new(109, 110, 2416, 2417),
        P::CString => PgTypeRoutineOids::new(2292, 2293, 2500, 2501),
        P::Any => PgTypeRoutineOids::new(2294, 2295, 0, 0),
        P::Trigger => PgTypeRoutineOids::new(2300, 2301, 0, 0),
        P::EventTrigger => PgTypeRoutineOids::new(3594, 3595, 0, 0),
        P::AnyElement => PgTypeRoutineOids::new(2312, 2313, 0, 0),
        P::AnyNonArray => PgTypeRoutineOids::new(2777, 2778, 0, 0),
        P::AnyEnum => PgTypeRoutineOids::new(3504, 3505, 0, 0),
        P::AnyRange => PgTypeRoutineOids::new(3832, 3833, 0, 0),
        P::AnyMultiRange => PgTypeRoutineOids::new(4229, 4230, 0, 0),
        P::AnyCompatibleMultiRange => PgTypeRoutineOids::new(4226, 4227, 0, 0),
        P::AnyCompatible => PgTypeRoutineOids::new(5086, 5087, 0, 0),
        P::AnyCompatibleArray => PgTypeRoutineOids::new(5088, 5089, 5090, 5091),
        P::AnyCompatibleNonArray => PgTypeRoutineOids::new(5092, 5093, 0, 0),
        P::AnyCompatibleRange => PgTypeRoutineOids::new(5094, 5095, 0, 0),
    }
}

/// Each array element or legacy domain base is one inherited collation lookup.
pub(super) fn type_collation_steps(ty: &ColumnType) -> impl Iterator<Item = Option<i64>> + '_ {
    let mut next = Some(ty);
    std::iter::from_fn(move || {
        let oid = match next.take()? {
            ColumnType::Base(reference) => i64::from(reference.metadata.collation_oid),
            ColumnType::Named(name) => {
                unreachable!("unresolved declaration type {name} reached catalog projection")
            }
            ColumnType::Name
            | ColumnType::Domain {
                oid: 13_310 | 13_312 | 13_320,
                collation_oid: None,
                ..
            } => 950,
            ColumnType::PgNodeTree
            | ColumnType::Statistics(_)
            | ColumnType::Text
            | ColumnType::Varchar(_)
            | ColumnType::Bpchar
            | ColumnType::Character(_) => 100,
            ColumnType::Domain {
                collation_oid: Some(oid),
                ..
            } => i64::from(*oid),
            ColumnType::Array(base) | ColumnType::Domain { base, .. } => {
                next = Some(base);
                return Some(None);
            }
            _ => 0,
        };
        Some(Some(oid))
    })
}

pub const ARRAY_SUBSCRIPT_HANDLER: i64 = 6179;
pub const RAW_ARRAY_SUBSCRIPT_HANDLER: i64 = 6180;
pub const JSONB_SUBSCRIPT_HANDLER: i64 = 6098;

/// A built-in scalar with a declared element type uses fixed-size raw array access.
pub const fn scalar_subscript_handler(element_oid: i64) -> i64 {
    if element_oid == 0 {
        0
    } else {
        RAW_ARRAY_SUBSCRIPT_HANDLER
    }
}

pub fn pg_type_subscript_handler(ty: &ColumnType) -> i64 {
    match ty {
        ColumnType::Base(reference) => i64::from(reference.metadata.hooks.subscript),
        ColumnType::Named(name) => {
            unreachable!("unresolved declaration type {name} reached catalog projection")
        }
        ColumnType::Array(_) | ColumnType::Int2Vector | ColumnType::OidVector => {
            ARRAY_SUBSCRIPT_HANDLER
        }
        ColumnType::JSONB => JSONB_SUBSCRIPT_HANDLER,
        _ => scalar_subscript_handler(pg_type_element_oid(ty)),
    }
}

pub fn pg_type_modifier(ty: &ColumnType) -> i64 {
    if let ColumnType::IntervalWithFields { fields, precision } = ty {
        return (i64::from(fields.modifier_mask()) << 16) | i64::from(precision.unwrap_or(65535));
    }
    if let Some(precision) = ty.temporal_precision() {
        return i64::from(precision);
    }
    match ty {
        ColumnType::Named(name) => {
            unreachable!("unresolved declaration type {name} reached catalog projection")
        }
        // PostgreSQL stores varlena type modifiers with a four-byte header.
        ColumnType::Character(length) | ColumnType::Varchar(Some(length)) => i64::from(*length) + 4,
        ColumnType::Bit(Some(length)) | ColumnType::VarBit(Some(length)) => i64::from(*length),
        ColumnType::Numeric {
            precision: Some(precision),
            scale,
        } => ((i64::from(*precision) << 16) | (i64::from(scale.unwrap_or(0)) & 0x7ff)) + 4,
        ColumnType::Array(element) => pg_type_modifier(element),
        _ => -1,
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PgTypeRoutineOids {
    pub input: i64,
    pub output: i64,
    pub receive: i64,
    pub send: i64,
    pub modifier_input: i64,
    pub modifier_output: i64,
    pub analyze: i64,
}

impl PgTypeRoutineOids {
    // A domain checks its constraints on input and inherits output from its base.
    const fn domain(base: Self) -> Self {
        Self::new(2597, base.output, 2598, base.send)
    }

    /// `pg_catalog.shell_in` and `pg_catalog.shell_out` on an undefined type.
    pub const SHELL: Self = Self::new(2398, 2399, 0, 0);

    pub const fn new(input: i64, output: i64, receive: i64, send: i64) -> Self {
        Self {
            input,
            output,
            receive,
            send,
            modifier_input: 0,
            modifier_output: 0,
            analyze: 0,
        }
    }

    const fn with_analyze(mut self, analyze: i64) -> Self {
        self.analyze = analyze;
        self
    }

    const fn with_modifier(mut self, input: i64, output: i64) -> Self {
        self.modifier_input = input;
        self.modifier_output = output;
        self
    }

    /// Array I/O and statistics use the array handlers. Element modifiers apply to arrays of non-domain elements.
    pub const fn for_array(element: Option<Self>) -> Self {
        let mut routines = Self::new(750, 751, 2400, 2401).with_analyze(3816);
        if let Some(element) = element {
            routines = routines.with_modifier(element.modifier_input, element.modifier_output);
        }
        routines
    }
}

pub fn pg_type_routine_oids(ty: &ColumnType) -> PgTypeRoutineOids {
    match ty {
        ColumnType::Array(element) => array_routine_oids(element),
        ColumnType::Domain { base, .. } => PgTypeRoutineOids::domain(pg_type_routine_oids(base)),
        ColumnType::Named(name) => {
            unreachable!("unresolved declaration type {name} reached catalog projection")
        }
        ColumnType::Boolean => PgTypeRoutineOids::new(1242, 1243, 2436, 2437),
        ColumnType::Shell(_) => PgTypeRoutineOids::SHELL,
        ColumnType::Base(reference) => reference.metadata.routine_oids(),
        ColumnType::Enum(_) => PgTypeRoutineOids::new(3506, 3507, 3532, 3533),
        ColumnType::Composite(_) | ColumnType::Record => {
            PgTypeRoutineOids::new(2290, 2291, 2402, 2403)
        }
        ColumnType::Void => PgTypeRoutineOids::new(2298, 2299, 3120, 3121),
        ColumnType::Bytea => PgTypeRoutineOids::new(1244, 31, 2412, 2413),
        ColumnType::Bit(_) => {
            PgTypeRoutineOids::new(1564, 1565, 2456, 2457).with_modifier(2919, 2920)
        }
        ColumnType::VarBit(_) => {
            PgTypeRoutineOids::new(1579, 1580, 2458, 2459).with_modifier(2902, 2921)
        }
        ColumnType::InternalChar => PgTypeRoutineOids::new(1245, 33, 2434, 2435),
        ColumnType::Name => PgTypeRoutineOids::new(34, 35, 2422, 2423),
        ColumnType::BigInteger => PgTypeRoutineOids::new(460, 461, 2408, 2409),
        ColumnType::SmallInteger => PgTypeRoutineOids::new(38, 39, 2404, 2405),
        ColumnType::Int2Vector => PgTypeRoutineOids::new(40, 41, 2410, 2411),
        ColumnType::Integer => PgTypeRoutineOids::new(42, 43, 2406, 2407),
        ColumnType::Regproc => PgTypeRoutineOids::new(44, 45, 2444, 2445),
        ColumnType::Regprocedure => PgTypeRoutineOids::new(2212, 2213, 2446, 2447),
        ColumnType::Regoper => PgTypeRoutineOids::new(2214, 2215, 2448, 2449),
        ColumnType::Regoperator => PgTypeRoutineOids::new(2216, 2217, 2450, 2451),
        ColumnType::Regclass => PgTypeRoutineOids::new(2218, 2219, 2452, 2453),
        ColumnType::Regcollation => PgTypeRoutineOids::new(4193, 4194, 4196, 4197),
        ColumnType::Regconfig => REGCONFIG_IO,
        ColumnType::Regdictionary => REGDICTIONARY_IO,
        ColumnType::Regnamespace => PgTypeRoutineOids::new(4084, 4085, 4087, 4088),
        ColumnType::Regrole => PgTypeRoutineOids::new(4098, 4092, 4094, 4095),
        ColumnType::Text | ColumnType::RefCursor => PgTypeRoutineOids::new(46, 47, 2414, 2415),
        ColumnType::Oid => PgTypeRoutineOids::new(1798, 1799, 2418, 2419),
        ColumnType::Xid => PgTypeRoutineOids::new(50, 51, 2440, 2441),
        ColumnType::TupleIdentifier => super::builtin_routines::TID_IO,
        ColumnType::LogSequenceNumber => super::builtin_routines::lsn::IO,
        ColumnType::CommandId => super::builtin_routines::CID_IO,
        ColumnType::OidVector => PgTypeRoutineOids::new(54, 55, 2420, 2421),
        ColumnType::JSON => PgTypeRoutineOids::new(321, 322, 323, 324),
        ColumnType::Xml => PgTypeRoutineOids::new(2893, 2894, 2898, 2899),
        ColumnType::TSQuery => PgTypeRoutineOids::new(3612, 3613, 3641, 3640),
        ColumnType::TSVector => PgTypeRoutineOids {
            analyze: 3688,
            ..PgTypeRoutineOids::new(3610, 3611, 3639, 3638)
        },
        ColumnType::PgNodeTree => PgTypeRoutineOids::new(195, 196, 197, 198),
        ColumnType::Statistics(kind) => kind.routines(),
        ColumnType::Real => PgTypeRoutineOids::new(200, 201, 2424, 2425),
        ColumnType::DoublePrecision => PgTypeRoutineOids::new(214, 215, 2426, 2427),
        ColumnType::ACLItem => PgTypeRoutineOids::new(1031, 1032, 0, 0),
        ColumnType::Bpchar | ColumnType::Character(_) => {
            PgTypeRoutineOids::new(1044, 1045, 2430, 2431).with_modifier(2913, 2914)
        }
        ColumnType::Varchar(_) => {
            PgTypeRoutineOids::new(1046, 1047, 2432, 2433).with_modifier(2915, 2916)
        }
        ColumnType::Date => PgTypeRoutineOids::new(1084, 1085, 2468, 2469),
        ColumnType::Time | ColumnType::TimePrecision(_) => {
            PgTypeRoutineOids::new(1143, 1144, 2470, 2471).with_modifier(2909, 2910)
        }
        ColumnType::Timestamp | ColumnType::TimestampPrecision(_) => {
            PgTypeRoutineOids::new(1312, 1313, 2474, 2475).with_modifier(2905, 2906)
        }
        ColumnType::TimestampTz | ColumnType::TimestampTzPrecision(_) => {
            PgTypeRoutineOids::new(1150, 1151, 2476, 2477).with_modifier(2907, 2908)
        }
        ColumnType::Interval | ColumnType::IntervalWithFields { .. } => {
            PgTypeRoutineOids::new(1160, 1161, 2478, 2479).with_modifier(2903, 2904)
        }
        ColumnType::TimeTz | ColumnType::TimeTzPrecision(_) => {
            PgTypeRoutineOids::new(1350, 1351, 2472, 2473).with_modifier(2911, 2912)
        }
        ColumnType::Numeric { .. } => {
            PgTypeRoutineOids::new(1701, 1702, 2460, 2461).with_modifier(2917, 2918)
        }
        ColumnType::Regtype => PgTypeRoutineOids::new(2220, 2221, 2454, 2455),
        ColumnType::AnyArray => PgTypeRoutineOids::new(2296, 2297, 2502, 2503),
        ColumnType::Pseudo(pseudo) => pseudo_routine_oids(*pseudo),
        ColumnType::Inet => PgTypeRoutineOids::new(910, 911, 2496, 2497),
        ColumnType::Point => PgTypeRoutineOids::new(117, 118, 2428, 2429),
        ColumnType::JSONPath => PgTypeRoutineOids::new(4001, 4003, 4002, 4004),
        ColumnType::Uuid => PgTypeRoutineOids::new(2952, 2953, 2961, 2962),
        ColumnType::JSONB => PgTypeRoutineOids::new(3806, 3804, 3805, 3803),
        ColumnType::Range(_) | ColumnType::DeclaredRange(_) => {
            PgTypeRoutineOids::new(3834, 3835, 3836, 3837).with_analyze(3916)
        }
        ColumnType::Multirange(_) | ColumnType::DeclaredMultirange(_) => {
            PgTypeRoutineOids::new(4231, 4232, 4233, 4234).with_analyze(4242)
        }
        ColumnType::Vector(_) | ColumnType::Tensor(_) => PgTypeRoutineOids::new(0, 0, 0, 0),
    }
}

/// The default `PostgreSQL` element separator when a type declares none.
pub const DEFAULT_TYPE_DELIMITER: u8 = b',';

/// Domains and generated arrays inherit the base type's separator.
#[must_use]
pub fn pg_type_delimiter(mut ty: &ColumnType) -> char {
    loop {
        match ty {
            ColumnType::Domain { base, .. } | ColumnType::Array(base) => ty = base,
            ColumnType::Base(reference) => return char::from(reference.metadata.delimiter),
            _ => return char::from(DEFAULT_TYPE_DELIMITER),
        }
    }
}

pub fn column_type_name(ty: &ColumnType) -> &str {
    match ty {
        ColumnType::Named(name) => name,
        ColumnType::Shell(reference) => &reference.name,
        ColumnType::Base(reference) => &reference.name,
        ColumnType::Enum(reference) => &reference.name,
        ColumnType::Composite(reference) => &reference.name,
        ColumnType::DeclaredRange(reference) | ColumnType::DeclaredMultirange(reference) => {
            &reference.name
        }
        ColumnType::SmallInteger => "smallint",
        ColumnType::Integer => "integer",
        ColumnType::BigInteger => "bigint",
        ColumnType::Oid => "oid",
        ColumnType::Xid => "xid",
        ColumnType::CommandId => OperandType::Cid.catalog_name(),
        ColumnType::TupleIdentifier => OperandType::Tid.catalog_name(),
        ColumnType::LogSequenceNumber => OperandType::LogSequenceNumber.catalog_name(),
        ColumnType::Boolean => "boolean",
        ColumnType::Void => RoutinePseudoType::Void.name(),
        ColumnType::Text => "text",
        ColumnType::RefCursor => "refcursor",
        ColumnType::Name => "name",
        ColumnType::Inet => OperandType::Inet.catalog_name(),
        ColumnType::Point => OperandType::Point.catalog_name(),
        ColumnType::JSONPath => OperandType::JSONPath.catalog_name(),
        ColumnType::Uuid => "uuid",
        ColumnType::Varchar(_) => "character varying",
        ColumnType::Bpchar => "character",
        ColumnType::Character(_) => "character",
        ColumnType::Real => "real",
        ColumnType::DoublePrecision => "double precision",
        ColumnType::Numeric { .. } => "numeric",
        ColumnType::JSON => "json",
        ColumnType::Xml => "xml",
        ColumnType::TSVector => OperandType::TSVector.catalog_name(),
        ColumnType::TSQuery => OperandType::TSQuery.catalog_name(),
        ColumnType::JSONB => "jsonb",
        ColumnType::Bytea => "bytea",
        ColumnType::Bit(_) => "bit",
        ColumnType::VarBit(_) => "bit varying",
        ColumnType::InternalChar => "\"char\"",
        ColumnType::Regproc => "regproc",
        ColumnType::Regprocedure => "regprocedure",
        ColumnType::Regoper => "regoper",
        ColumnType::Regoperator => "regoperator",
        ColumnType::Regclass => "regclass",
        ColumnType::Regcollation => "regcollation",
        ColumnType::Regconfig => "regconfig",
        ColumnType::Regdictionary => "regdictionary",
        ColumnType::Regnamespace => "regnamespace",
        ColumnType::Regrole => "regrole",
        ColumnType::Regtype => "regtype",
        ColumnType::PgNodeTree => "pg_node_tree",
        ColumnType::Statistics(kind) => kind.type_name(),
        ColumnType::ACLItem => "aclitem",
        ColumnType::Int2Vector => "int2vector",
        ColumnType::OidVector => "oidvector",
        ColumnType::AnyArray => "anyarray",
        ColumnType::Pseudo(pseudo) => pseudo.name(),
        ColumnType::Record => "record",
        ColumnType::Array(_) => "array",
        ColumnType::Date => "date",
        ColumnType::Time | ColumnType::TimePrecision(_) => "time",
        ColumnType::TimeTz | ColumnType::TimeTzPrecision(_) => "time with time zone",
        ColumnType::Timestamp | ColumnType::TimestampPrecision(_) => "timestamp",
        ColumnType::TimestampTz | ColumnType::TimestampTzPrecision(_) => "timestamp with time zone",
        ColumnType::Interval | ColumnType::IntervalWithFields { .. } => "interval",
        ColumnType::Range(subtype) => subtype.range_name(),
        ColumnType::Multirange(subtype) => subtype.multirange_name(),
        ColumnType::Vector(_) => "vector",
        ColumnType::Tensor(_) => "tensor",
        ColumnType::Domain { name, .. } => name,
    }
}

fn array_routine_oids(element: &ColumnType) -> PgTypeRoutineOids {
    PgTypeRoutineOids::for_array(
        (!matches!(element, ColumnType::Domain { .. })).then(|| pg_type_routine_oids(element)),
    )
}
