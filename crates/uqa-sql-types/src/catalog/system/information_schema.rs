//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Predefined domains from the `PostgreSQL` information schema. A column and
//! the corresponding catalog row refer to the same declaration.

use super::{ColumnType, SystemDomain};
use crate::catalog::type_metadata::C_COLLATION_OID;

const fn domain(
    oid: u32,
    name: &'static str,
    base: ColumnType,
    collation_oid: Option<u32>,
) -> SystemDomain {
    SystemDomain {
        schema: "information_schema",
        name,
        oid,
        array: Some(oid - 1),
        base,
        collation_oid,
    }
}

pub static CARDINAL_NUMBER: SystemDomain =
    domain(13_307, "cardinal_number", ColumnType::Integer, None);
pub static CHARACTER_DATA: SystemDomain = domain(
    13_310,
    "character_data",
    ColumnType::Varchar(None),
    Some(C_COLLATION_OID),
);
pub static SQL_IDENTIFIER: SystemDomain = domain(
    13_312,
    "sql_identifier",
    ColumnType::Name,
    Some(C_COLLATION_OID),
);
pub static TIME_STAMP: SystemDomain = domain(
    13_318,
    "time_stamp",
    ColumnType::TimestampTzPrecision(2),
    None,
);
pub static YES_OR_NO: SystemDomain = domain(
    13_320,
    "yes_or_no",
    ColumnType::Varchar(Some(3)),
    Some(C_COLLATION_OID),
);

pub const ALL: [&SystemDomain; 5] = [
    &CARDINAL_NUMBER,
    &CHARACTER_DATA,
    &SQL_IDENTIFIER,
    &TIME_STAMP,
    &YES_OR_NO,
];

pub(crate) fn collation(oid: u32) -> Option<u32> {
    ALL.into_iter().find(|decl| decl.oid == oid)?.collation_oid
}
