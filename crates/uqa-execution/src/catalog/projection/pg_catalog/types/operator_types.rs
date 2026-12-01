//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog-only scalar and array types referenced by bootstrap operators, operator classes and their routines.

use super::{schema_oid, PgTypeCatalogMetadata, PgTypeRoutineOids};
use uqa_sql::catalog::{operators::OperandType, type_metadata::pg_array_align};

struct Definition {
    operand: OperandType,
    array_oid: i64,
    array_name: &'static str,
    len: i64,
    by_value: bool,
    align: &'static str,
    storage: &'static str,
    category: &'static str,
    preferred: bool,
    delimiter: &'static str,
    element_oid: i64,
    routines: PgTypeRoutineOids,
}

const fn definition(
    operand: OperandType,
    (array_oid, array_name): (i64, &'static str),
    (len, by_value, align, storage): (i64, bool, &'static str, &'static str),
    (category, preferred): (&'static str, bool),
    delimiter: &'static str,
    element_oid: i64,
    [input, output, receive, send]: [i64; 4],
) -> Definition {
    Definition {
        operand,
        array_oid,
        array_name,
        len,
        by_value,
        align,
        storage,
        category,
        preferred,
        delimiter,
        element_oid,
        routines: PgTypeRoutineOids::new(input, output, receive, send),
    }
}

#[rustfmt::skip]
const TYPES: &[Definition] = &[
    definition(OperandType::Tid, (1010, "_tid"), (6, false, "s", "p"), ("U", false), ",", 0, [48, 49, 2438, 2439]),
    definition(OperandType::Cid, (1012, "_cid"), (4, true, "i", "p"), ("U", false), ",", 0, [52, 53, 2442, 2443]),
    definition(OperandType::Point, (1017, "_point"), (16, false, "d", "p"), ("G", false), ",", 701, [117, 118, 2428, 2429]),
    definition(OperandType::Lseg, (1018, "_lseg"), (32, false, "d", "p"), ("G", false), ",", 600, [119, 120, 2480, 2481]),
    definition(OperandType::Path, (1019, "_path"), (-1, false, "d", "x"), ("G", false), ",", 0, [121, 122, 2482, 2483]),
    definition(OperandType::Box, (1020, "_box"), (32, false, "d", "p"), ("G", false), ";", 600, [123, 124, 2484, 2485]),
    definition(OperandType::Polygon, (1027, "_polygon"), (-1, false, "d", "x"), ("G", false), ",", 0, [347, 348, 2486, 2487]),
    definition(OperandType::Line, (629, "_line"), (24, false, "d", "p"), ("G", false), ",", 701, [1490, 1491, 2488, 2489]),
    definition(OperandType::Cidr, (651, "_cidr"), (-1, false, "i", "m"), ("I", false), ",", 0, [1267, 1427, 2498, 2499]),
    definition(OperandType::Circle, (719, "_circle"), (24, false, "d", "p"), ("G", false), ",", 0, [1450, 1451, 2490, 2491]),
    definition(OperandType::MacAddr8, (775, "_macaddr8"), (8, false, "i", "p"), ("U", false), ",", 0, [4110, 4111, 3446, 3447]),
    definition(OperandType::Money, (791, "_money"), (8, true, "d", "p"), ("N", false), ",", 0, [886, 887, 2492, 2493]),
    definition(OperandType::MacAddr, (1040, "_macaddr"), (6, false, "i", "p"), ("U", false), ",", 0, [436, 437, 2494, 2495]),
    definition(OperandType::Inet, (1041, "_inet"), (-1, false, "i", "m"), ("I", true), ",", 0, [910, 911, 2496, 2497]),
    definition(OperandType::PgLsn, (3221, "_pg_lsn"), (8, true, "d", "p"), ("U", false), ",", 0, [3229, 3230, 3238, 3239]),
    definition(OperandType::TsQuery, (3645, "_tsquery"), (-1, false, "i", "p"), ("U", false), ",", 0, [3612, 3613, 3641, 3640]),
    definition(OperandType::GtsVector, (3644, "_gtsvector"), (-1, false, "i", "p"), ("U", false), ",", 0, [3646, 3647, 0, 0]),
    definition(OperandType::JsonPath, (4073, "_jsonpath"), (-1, false, "i", "x"), ("U", false), ",", 0, [4001, 4003, 4002, 4004]),
    definition(OperandType::Xid8, (271, "_xid8"), (8, true, "d", "p"), ("U", false), ",", 0, [5070, 5081, 5082, 5083]),
];

pub(super) fn metadata() -> impl Iterator<Item = PgTypeCatalogMetadata<'static>> {
    TYPES.iter().flat_map(|ty| {
        let scalar = PgTypeCatalogMetadata {
            oid: i64::from(ty.operand as u32),
            name: ty.operand.catalog_name().into(),
            namespace_oid: schema_oid("pg_catalog"),
            len: ty.len,
            by_value: ty.by_value,
            kind: "b",
            category: ty.category,
            preferred: ty.preferred,
            delimiter: ty.delimiter,
            relation_oid: 0,
            subscript: if ty.element_oid == 0 { 0 } else { 6180 },
            element_oid: ty.element_oid,
            array_oid: ty.array_oid,
            routines: ty.routines,
            align: ty.align,
            storage: ty.storage,
            base_oid: 0,
            type_modifier: -1,
            collation_oid: 0,
        };
        let array = PgTypeCatalogMetadata {
            oid: ty.array_oid,
            name: ty.array_name.into(),
            len: -1,
            by_value: false,
            category: "A",
            preferred: false,
            subscript: 6179,
            element_oid: scalar.oid,
            array_oid: 0,
            routines: PgTypeRoutineOids::for_array(Some(ty.routines)),
            align: pg_array_align(ty.align),
            storage: "x",
            ..scalar
        };
        [scalar, array]
    })
}
