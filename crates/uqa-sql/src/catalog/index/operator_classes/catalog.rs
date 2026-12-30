//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Built-in `pg_opclass` identities in `PostgreSQL` 18.4. B-tree selection and catalog projection read the same B-tree definitions.

use super::builtin_btree_operator_classes;
use crate::catalog::{
    builtin_routines::AGEIndexFamily, index::operator_families::bootstrap_method,
};

#[derive(Clone, Copy)]
pub struct BuiltinOperatorClass {
    pub oid: u32,
    pub method: u32,
    pub name: &'static str,
    pub schema: &'static str,
    pub family: u32,
    pub input: u32,
    pub default: bool,
    pub key: u32,
}

pub fn builtin_operator_classes() -> impl Iterator<Item = BuiltinOperatorClass> {
    builtin_btree_operator_classes()
        .iter()
        .map(|btree| BuiltinOperatorClass {
            schema: btree.schema,
            oid: btree.oid,
            method: crate::catalog::access_methods::BTREE.oid.0,
            name: btree.name,
            family: btree.family_oid,
            input: btree.input_type_oid,
            default: btree.default,
            key: btree.storage_type_oid().unwrap_or(0),
        })
        .chain(OTHER_CLASSES.iter().copied())
        .chain(
            AGEIndexFamily::OTHER
                .into_iter()
                .map(|family| BuiltinOperatorClass {
                    schema: crate::catalog::AG_CATALOG_SCHEMA,
                    oid: family.class_oid(),
                    method: family.method.oid.0,
                    name: family.name,
                    family: family.family_oid(),
                    input: family.input.oid(),
                    default: true,
                    key: family.key,
                }),
        )
}

pub(super) fn native_hash_class(oid: u32) -> bool {
    OTHER_CLASSES
        .iter()
        .any(|class| class.oid == oid && class.method == crate::catalog::access_methods::HASH.oid.0)
}

const fn class(
    oid: u32,
    name: &'static str,
    family: u32,
    input: u32,
    default: bool,
    key: u32,
) -> BuiltinOperatorClass {
    BuiltinOperatorClass {
        oid,
        method: bootstrap_method(family),
        name,
        schema: crate::catalog::PG_CATALOG_SCHEMA,
        family,
        input,
        default,
        key,
    }
}

// pg_opclass in bootstrap OID order for hash, GiST, GIN, SP-GiST and BRIN.
const OTHER_CLASSES: &[BuiltinOperatorClass] = &[
    class(10001, "array_ops", 627, 2277, true, 0),
    class(10005, "bpchar_ops", 427, 1042, true, 0),
    class(10008, "char_ops", 431, 18, true, 0),
    class(10010, "cidr_ops", 1975, 869, false, 0),
    class(10011, "date_ops", 435, 1082, true, 0),
    class(10013, "float4_ops", 1971, 700, true, 0),
    class(10014, "float8_ops", 1971, 701, true, 0),
    class(10016, "inet_ops", 1975, 869, true, 0),
    class(10017, "inet_ops", 3550, 869, false, 0),
    class(10018, "inet_ops", 3794, 869, true, 0),
    class(10019, "int2_ops", 1977, 21, true, 0),
    class(10020, "int4_ops", 1977, 23, true, 0),
    class(10021, "int8_ops", 1977, 20, true, 0),
    class(10023, "interval_ops", 1983, 1186, true, 0),
    class(10025, "macaddr_ops", 1985, 829, true, 0),
    class(10027, "macaddr8_ops", 3372, 774, true, 0),
    class(10029, "name_ops", 1995, 19, true, 0),
    class(10030, "numeric_ops", 1998, 1700, true, 0),
    class(10031, "oid_ops", 1990, 26, true, 0),
    class(10033, "oidvector_ops", 1992, 30, true, 0),
    class(10035, "record_ops", 6194, 2249, true, 0),
    class(10037, "text_ops", 1995, 25, true, 0),
    class(10039, "time_ops", 1997, 1083, true, 0),
    class(10040, "timestamptz_ops", 1999, 1184, true, 0),
    class(10042, "timetz_ops", 2001, 1266, true, 0),
    class(10045, "varchar_ops", 1995, 25, false, 0),
    class(10046, "timestamp_ops", 2040, 1114, true, 0),
    class(10048, "bool_ops", 2222, 16, true, 0),
    class(10049, "bytea_ops", 2223, 17, true, 0),
    class(10051, "xid_ops", 2225, 28, true, 0),
    class(10052, "xid8_ops", 5032, 5069, true, 0),
    class(10054, "cid_ops", 2226, 29, true, 0),
    class(10055, "tid_ops", 2227, 27, true, 0),
    class(10056, "text_pattern_ops", 2229, 25, false, 0),
    class(10057, "varchar_pattern_ops", 2229, 25, false, 0),
    class(10058, "bpchar_pattern_ops", 2231, 1042, false, 0),
    class(10059, "aclitem_ops", 2235, 1033, true, 0),
    class(10060, "box_ops", 2593, 603, true, 0),
    class(10061, "point_ops", 1029, 600, true, 603),
    class(10062, "poly_ops", 2594, 604, true, 603),
    class(10063, "circle_ops", 2595, 718, true, 603),
    class(10064, "array_ops", 2745, 2277, true, 2283),
    class(10066, "uuid_ops", 2969, 2950, true, 0),
    class(10068, "pg_lsn_ops", 3254, 3220, true, 0),
    class(10070, "enum_ops", 3523, 3500, true, 0),
    class(10072, "tsvector_ops", 3655, 3614, true, 3642),
    class(10073, "tsvector_ops", 3659, 3614, true, 25),
    class(10075, "tsquery_ops", 3702, 3615, true, 20),
    class(10077, "range_ops", 3903, 3831, true, 0),
    class(10078, "range_ops", 3919, 3831, true, 0),
    class(10079, "range_ops", 3474, 3831, true, 0),
    class(10081, "multirange_ops", 4225, 4537, true, 0),
    class(10082, "multirange_ops", 6158, 4537, true, 3831),
    class(10083, "box_ops", 5000, 603, true, 0),
    class(10084, "quad_point_ops", 4015, 600, true, 0),
    class(10085, "kd_point_ops", 4016, 600, false, 0),
    class(10086, "text_ops", 4017, 25, true, 0),
    class(10087, "poly_ops", 5008, 604, true, 603),
    class(10089, "jsonb_ops", 4034, 3802, true, 0),
    class(10090, "jsonb_ops", 4036, 3802, true, 25),
    class(10091, "jsonb_path_ops", 4037, 3802, false, 23),
    class(10092, "bytea_minmax_ops", 4064, 17, true, 17),
    class(10093, "bytea_bloom_ops", 4578, 17, false, 17),
    class(10094, "char_minmax_ops", 4062, 18, true, 18),
    class(10095, "char_bloom_ops", 4577, 18, false, 18),
    class(10096, "name_minmax_ops", 4065, 19, true, 19),
    class(10097, "name_bloom_ops", 4579, 19, false, 19),
    class(10098, "int8_minmax_ops", 4054, 20, true, 20),
    class(10099, "int8_minmax_multi_ops", 4602, 20, false, 20),
    class(10100, "int8_bloom_ops", 4572, 20, false, 20),
    class(10101, "int2_minmax_ops", 4054, 21, true, 21),
    class(10102, "int2_minmax_multi_ops", 4602, 21, false, 21),
    class(10103, "int2_bloom_ops", 4572, 21, false, 21),
    class(10104, "int4_minmax_ops", 4054, 23, true, 23),
    class(10105, "int4_minmax_multi_ops", 4602, 23, false, 23),
    class(10106, "int4_bloom_ops", 4572, 23, false, 23),
    class(10107, "text_minmax_ops", 4056, 25, true, 25),
    class(10108, "text_bloom_ops", 4573, 25, false, 25),
    class(10109, "oid_minmax_ops", 4068, 26, true, 26),
    class(10110, "oid_minmax_multi_ops", 4606, 26, false, 26),
    class(10111, "oid_bloom_ops", 4580, 26, false, 26),
    class(10112, "tid_minmax_ops", 4069, 27, true, 27),
    class(10113, "tid_bloom_ops", 4581, 27, false, 27),
    class(10114, "tid_minmax_multi_ops", 4607, 27, false, 27),
    class(10115, "float4_minmax_ops", 4070, 700, true, 700),
    class(10116, "float4_minmax_multi_ops", 4608, 700, false, 700),
    class(10117, "float4_bloom_ops", 4582, 700, false, 700),
    class(10118, "float8_minmax_ops", 4070, 701, true, 701),
    class(10119, "float8_minmax_multi_ops", 4608, 701, false, 701),
    class(10120, "float8_bloom_ops", 4582, 701, false, 701),
    class(10121, "macaddr_minmax_ops", 4074, 829, true, 829),
    class(10122, "macaddr_minmax_multi_ops", 4609, 829, false, 829),
    class(10123, "macaddr_bloom_ops", 4583, 829, false, 829),
    class(10124, "macaddr8_minmax_ops", 4109, 774, true, 774),
    class(10125, "macaddr8_minmax_multi_ops", 4610, 774, false, 774),
    class(10126, "macaddr8_bloom_ops", 4584, 774, false, 774),
    class(10127, "inet_minmax_ops", 4075, 869, false, 869),
    class(10128, "inet_minmax_multi_ops", 4611, 869, false, 869),
    class(10129, "inet_bloom_ops", 4585, 869, false, 869),
    class(10130, "inet_inclusion_ops", 4102, 869, true, 869),
    class(10131, "bpchar_minmax_ops", 4076, 1042, true, 1042),
    class(10132, "bpchar_bloom_ops", 4586, 1042, false, 1042),
    class(10133, "time_minmax_ops", 4077, 1083, true, 1083),
    class(10134, "time_minmax_multi_ops", 4612, 1083, false, 1083),
    class(10135, "time_bloom_ops", 4587, 1083, false, 1083),
    class(10136, "date_minmax_ops", 4059, 1082, true, 1082),
    class(10137, "date_minmax_multi_ops", 4605, 1082, false, 1082),
    class(10138, "date_bloom_ops", 4576, 1082, false, 1082),
    class(10139, "timestamp_minmax_ops", 4059, 1114, true, 1114),
    class(10140, "timestamp_minmax_multi_ops", 4605, 1114, false, 1114),
    class(10141, "timestamp_bloom_ops", 4576, 1114, false, 1114),
    class(10142, "timestamptz_minmax_ops", 4059, 1184, true, 1184),
    class(
        10143,
        "timestamptz_minmax_multi_ops",
        4605,
        1184,
        false,
        1184,
    ),
    class(10144, "timestamptz_bloom_ops", 4576, 1184, false, 1184),
    class(10145, "interval_minmax_ops", 4078, 1186, true, 1186),
    class(10146, "interval_minmax_multi_ops", 4613, 1186, false, 1186),
    class(10147, "interval_bloom_ops", 4588, 1186, false, 1186),
    class(10148, "timetz_minmax_ops", 4058, 1266, true, 1266),
    class(10149, "timetz_minmax_multi_ops", 4604, 1266, false, 1266),
    class(10150, "timetz_bloom_ops", 4575, 1266, false, 1266),
    class(10151, "bit_minmax_ops", 4079, 1560, true, 1560),
    class(10152, "varbit_minmax_ops", 4080, 1562, true, 1562),
    class(10153, "numeric_minmax_ops", 4055, 1700, true, 1700),
    class(10154, "numeric_minmax_multi_ops", 4603, 1700, false, 1700),
    class(10155, "numeric_bloom_ops", 4574, 1700, false, 1700),
    class(10156, "uuid_minmax_ops", 4081, 2950, true, 2950),
    class(10157, "uuid_minmax_multi_ops", 4614, 2950, false, 2950),
    class(10158, "uuid_bloom_ops", 4589, 2950, false, 2950),
    class(10159, "range_inclusion_ops", 4103, 3831, true, 3831),
    class(10160, "pg_lsn_minmax_ops", 4082, 3220, true, 3220),
    class(10161, "pg_lsn_minmax_multi_ops", 4615, 3220, false, 3220),
    class(10162, "pg_lsn_bloom_ops", 4590, 3220, false, 3220),
    class(10163, "box_inclusion_ops", 4104, 603, true, 603),
];
