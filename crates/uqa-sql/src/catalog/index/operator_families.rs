//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Built-in operator family identities from `PostgreSQL` 18.4's `pg_opfamily`.

pub mod declared;
mod members;
mod procedures;
pub mod rows;
pub mod slots;
pub use members::{FamilyOperator, FAMILY_OPERATORS};
pub(crate) use procedures::btree_comparison_oid;
pub use procedures::{SupportProcedure, SUPPORT_PROCEDURES};

/// B-tree equality as defined by `BTEqualStrategyNumber`.
pub(crate) const BTREE_EQUAL_STRATEGY: i16 = 3;

/// Range, multirange and network `GiST` families use `RTOverlapStrategyNumber` for overlaps.
pub(crate) const GIST_OVERLAP_STRATEGY: i16 = 3;

fn builtin_operators() -> impl Iterator<Item = FamilyOperator> {
    use crate::catalog::builtin_routines::AGEIndexFamily;
    FAMILY_OPERATORS
        .iter()
        .copied()
        .chain(AGEIndexFamily::all().flat_map(AGEIndexFamily::operators))
}

pub(crate) fn search_operator(family: u32, left: u32, right: u32, strategy: i16) -> Option<u32> {
    builtin_operators().find_map(|member| {
        (member.family == family
            && member.left_type == left
            && member.right_type == right
            && member.strategy == strategy
            && member.sort_family == 0)
            .then_some(member.operator)
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OperatorFamily {
    pub oid: u32,
    pub method: u32,
    pub name: &'static str,
}

const fn family(oid: u32, method: u32, name: &'static str) -> OperatorFamily {
    OperatorFamily { oid, method, name }
}

pub const OPERATOR_FAMILIES: &[OperatorFamily] = &[
    family(397, 403, "array_ops"),
    family(423, 403, "bit_ops"),
    family(424, 403, "bool_ops"),
    family(426, 403, "bpchar_ops"),
    family(427, 405, "bpchar_ops"),
    family(428, 403, "bytea_ops"),
    family(429, 403, "char_ops"),
    family(431, 405, "char_ops"),
    family(434, 403, "datetime_ops"),
    family(435, 405, "date_ops"),
    family(627, 405, "array_ops"),
    family(1029, 783, "point_ops"),
    family(1970, 403, "float_ops"),
    family(1971, 405, "float_ops"),
    family(1974, 403, "network_ops"),
    family(1975, 405, "network_ops"),
    family(1976, 403, "integer_ops"),
    family(1977, 405, "integer_ops"),
    family(1982, 403, "interval_ops"),
    family(1983, 405, "interval_ops"),
    family(1984, 403, "macaddr_ops"),
    family(1985, 405, "macaddr_ops"),
    family(1988, 403, "numeric_ops"),
    family(1989, 403, "oid_ops"),
    family(1990, 405, "oid_ops"),
    family(1991, 403, "oidvector_ops"),
    family(1992, 405, "oidvector_ops"),
    family(1994, 403, "text_ops"),
    family(1995, 405, "text_ops"),
    family(1996, 403, "time_ops"),
    family(1997, 405, "time_ops"),
    family(1998, 405, "numeric_ops"),
    family(1999, 405, "timestamptz_ops"),
    family(2000, 403, "timetz_ops"),
    family(2001, 405, "timetz_ops"),
    family(2002, 403, "varbit_ops"),
    family(2040, 405, "timestamp_ops"),
    family(2095, 403, "text_pattern_ops"),
    family(2097, 403, "bpchar_pattern_ops"),
    family(2099, 403, "money_ops"),
    family(2222, 405, "bool_ops"),
    family(2223, 405, "bytea_ops"),
    family(2225, 405, "xid_ops"),
    family(2226, 405, "cid_ops"),
    family(2227, 405, "tid_ops"),
    family(2229, 405, "text_pattern_ops"),
    family(2231, 405, "bpchar_pattern_ops"),
    family(2235, 405, "aclitem_ops"),
    family(2593, 783, "box_ops"),
    family(2594, 783, "poly_ops"),
    family(2595, 783, "circle_ops"),
    family(2745, 2742, "array_ops"),
    family(2789, 403, "tid_ops"),
    family(2968, 403, "uuid_ops"),
    family(2969, 405, "uuid_ops"),
    family(2994, 403, "record_ops"),
    family(3194, 403, "record_image_ops"),
    family(3253, 403, "pg_lsn_ops"),
    family(3254, 405, "pg_lsn_ops"),
    family(3371, 403, "macaddr8_ops"),
    family(3372, 405, "macaddr8_ops"),
    family(3474, 4000, "range_ops"),
    family(3522, 403, "enum_ops"),
    family(3523, 405, "enum_ops"),
    family(3550, 783, "network_ops"),
    family(3626, 403, "tsvector_ops"),
    family(3655, 783, "tsvector_ops"),
    family(3659, 2742, "tsvector_ops"),
    family(3683, 403, "tsquery_ops"),
    family(3702, 783, "tsquery_ops"),
    family(3794, 4000, "network_ops"),
    family(3901, 403, "range_ops"),
    family(3903, 405, "range_ops"),
    family(3919, 783, "range_ops"),
    family(4015, 4000, "quad_point_ops"),
    family(4016, 4000, "kd_point_ops"),
    family(4017, 4000, "text_ops"),
    family(4033, 403, "jsonb_ops"),
    family(4034, 405, "jsonb_ops"),
    family(4036, 2742, "jsonb_ops"),
    family(4037, 2742, "jsonb_path_ops"),
    family(4054, 3580, "integer_minmax_ops"),
    family(4055, 3580, "numeric_minmax_ops"),
    family(4056, 3580, "text_minmax_ops"),
    family(4058, 3580, "timetz_minmax_ops"),
    family(4059, 3580, "datetime_minmax_ops"),
    family(4062, 3580, "char_minmax_ops"),
    family(4064, 3580, "bytea_minmax_ops"),
    family(4065, 3580, "name_minmax_ops"),
    family(4068, 3580, "oid_minmax_ops"),
    family(4069, 3580, "tid_minmax_ops"),
    family(4070, 3580, "float_minmax_ops"),
    family(4074, 3580, "macaddr_minmax_ops"),
    family(4075, 3580, "network_minmax_ops"),
    family(4076, 3580, "bpchar_minmax_ops"),
    family(4077, 3580, "time_minmax_ops"),
    family(4078, 3580, "interval_minmax_ops"),
    family(4079, 3580, "bit_minmax_ops"),
    family(4080, 3580, "varbit_minmax_ops"),
    family(4081, 3580, "uuid_minmax_ops"),
    family(4082, 3580, "pg_lsn_minmax_ops"),
    family(4102, 3580, "network_inclusion_ops"),
    family(4103, 3580, "range_inclusion_ops"),
    family(4104, 3580, "box_inclusion_ops"),
    family(4109, 3580, "macaddr8_minmax_ops"),
    family(4199, 403, "multirange_ops"),
    family(4225, 405, "multirange_ops"),
    family(4572, 3580, "integer_bloom_ops"),
    family(4573, 3580, "text_bloom_ops"),
    family(4574, 3580, "numeric_bloom_ops"),
    family(4575, 3580, "timetz_bloom_ops"),
    family(4576, 3580, "datetime_bloom_ops"),
    family(4577, 3580, "char_bloom_ops"),
    family(4578, 3580, "bytea_bloom_ops"),
    family(4579, 3580, "name_bloom_ops"),
    family(4580, 3580, "oid_bloom_ops"),
    family(4581, 3580, "tid_bloom_ops"),
    family(4582, 3580, "float_bloom_ops"),
    family(4583, 3580, "macaddr_bloom_ops"),
    family(4584, 3580, "macaddr8_bloom_ops"),
    family(4585, 3580, "network_bloom_ops"),
    family(4586, 3580, "bpchar_bloom_ops"),
    family(4587, 3580, "time_bloom_ops"),
    family(4588, 3580, "interval_bloom_ops"),
    family(4589, 3580, "uuid_bloom_ops"),
    family(4590, 3580, "pg_lsn_bloom_ops"),
    family(4602, 3580, "integer_minmax_multi_ops"),
    family(4603, 3580, "numeric_minmax_multi_ops"),
    family(4604, 3580, "timetz_minmax_multi_ops"),
    family(4605, 3580, "datetime_minmax_multi_ops"),
    family(4606, 3580, "oid_minmax_multi_ops"),
    family(4607, 3580, "tid_minmax_multi_ops"),
    family(4608, 3580, "float_minmax_multi_ops"),
    family(4609, 3580, "macaddr_minmax_multi_ops"),
    family(4610, 3580, "macaddr8_minmax_multi_ops"),
    family(4611, 3580, "network_minmax_multi_ops"),
    family(4612, 3580, "time_minmax_multi_ops"),
    family(4613, 3580, "interval_minmax_multi_ops"),
    family(4614, 3580, "uuid_minmax_multi_ops"),
    family(4615, 3580, "pg_lsn_minmax_multi_ops"),
    family(5000, 4000, "box_ops"),
    family(5008, 4000, "poly_ops"),
    family(5032, 405, "xid8_ops"),
    family(5067, 403, "xid8_ops"),
    family(6158, 783, "multirange_ops"),
    family(6194, 405, "record_ops"),
];
