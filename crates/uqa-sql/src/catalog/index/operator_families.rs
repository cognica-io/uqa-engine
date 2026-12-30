//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Built-in operator family identities from `PostgreSQL` 18.4's `pg_opfamily`.

use crate::catalog::access_methods::{AccessMethod, BRIN, BTREE, GIN, GIST, HASH, SPGIST};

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

/// Equality is the only search strategy of the hash access method.
pub(crate) const HASH_EQUAL_STRATEGY: i16 = 1;

/// Range, multirange and network `GiST` families use `RTOverlapStrategyNumber` for overlaps.
pub(crate) const GIST_OVERLAP_STRATEGY: i16 = 3;

pub(super) fn builtin_operators() -> impl Iterator<Item = FamilyOperator> {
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

const fn family(oid: u32, method: AccessMethod, name: &'static str) -> OperatorFamily {
    OperatorFamily {
        oid,
        method: method.oid.0,
        name,
    }
}

/// Resolve the access method of a bootstrap class or strategy at compile time.
/// A declaration with no owning family must fail to compile.
pub(super) const fn bootstrap_method(family_oid: u32) -> u32 {
    let mut i = 0;
    while i < OPERATOR_FAMILIES.len() {
        let entry = OPERATOR_FAMILIES[i];
        if entry.oid == family_oid {
            return entry.method;
        }
        i += 1;
    }
    panic!("missing bootstrap operator family")
}

pub const OPERATOR_FAMILIES: &[OperatorFamily] = &[
    family(397, BTREE, "array_ops"),
    family(423, BTREE, "bit_ops"),
    family(424, BTREE, "bool_ops"),
    family(426, BTREE, "bpchar_ops"),
    family(427, HASH, "bpchar_ops"),
    family(428, BTREE, "bytea_ops"),
    family(429, BTREE, "char_ops"),
    family(431, HASH, "char_ops"),
    family(434, BTREE, "datetime_ops"),
    family(435, HASH, "date_ops"),
    family(627, HASH, "array_ops"),
    family(1029, GIST, "point_ops"),
    family(1970, BTREE, "float_ops"),
    family(1971, HASH, "float_ops"),
    family(1974, BTREE, "network_ops"),
    family(1975, HASH, "network_ops"),
    family(1976, BTREE, "integer_ops"),
    family(1977, HASH, "integer_ops"),
    family(1982, BTREE, "interval_ops"),
    family(1983, HASH, "interval_ops"),
    family(1984, BTREE, "macaddr_ops"),
    family(1985, HASH, "macaddr_ops"),
    family(1988, BTREE, "numeric_ops"),
    family(1989, BTREE, "oid_ops"),
    family(1990, HASH, "oid_ops"),
    family(1991, BTREE, "oidvector_ops"),
    family(1992, HASH, "oidvector_ops"),
    family(1994, BTREE, "text_ops"),
    family(1995, HASH, "text_ops"),
    family(1996, BTREE, "time_ops"),
    family(1997, HASH, "time_ops"),
    family(1998, HASH, "numeric_ops"),
    family(1999, HASH, "timestamptz_ops"),
    family(2000, BTREE, "timetz_ops"),
    family(2001, HASH, "timetz_ops"),
    family(2002, BTREE, "varbit_ops"),
    family(2040, HASH, "timestamp_ops"),
    family(2095, BTREE, "text_pattern_ops"),
    family(2097, BTREE, "bpchar_pattern_ops"),
    family(2099, BTREE, "money_ops"),
    family(2222, HASH, "bool_ops"),
    family(2223, HASH, "bytea_ops"),
    family(2225, HASH, "xid_ops"),
    family(2226, HASH, "cid_ops"),
    family(2227, HASH, "tid_ops"),
    family(2229, HASH, "text_pattern_ops"),
    family(2231, HASH, "bpchar_pattern_ops"),
    family(2235, HASH, "aclitem_ops"),
    family(2593, GIST, "box_ops"),
    family(2594, GIST, "poly_ops"),
    family(2595, GIST, "circle_ops"),
    family(2745, GIN, "array_ops"),
    family(2789, BTREE, "tid_ops"),
    family(2968, BTREE, "uuid_ops"),
    family(2969, HASH, "uuid_ops"),
    family(2994, BTREE, "record_ops"),
    family(3194, BTREE, "record_image_ops"),
    family(3253, BTREE, "pg_lsn_ops"),
    family(3254, HASH, "pg_lsn_ops"),
    family(3371, BTREE, "macaddr8_ops"),
    family(3372, HASH, "macaddr8_ops"),
    family(3474, SPGIST, "range_ops"),
    family(3522, BTREE, "enum_ops"),
    family(3523, HASH, "enum_ops"),
    family(3550, GIST, "network_ops"),
    family(3626, BTREE, "tsvector_ops"),
    family(3655, GIST, "tsvector_ops"),
    family(3659, GIN, "tsvector_ops"),
    family(3683, BTREE, "tsquery_ops"),
    family(3702, GIST, "tsquery_ops"),
    family(3794, SPGIST, "network_ops"),
    family(3901, BTREE, "range_ops"),
    family(3903, HASH, "range_ops"),
    family(3919, GIST, "range_ops"),
    family(4015, SPGIST, "quad_point_ops"),
    family(4016, SPGIST, "kd_point_ops"),
    family(4017, SPGIST, "text_ops"),
    family(4033, BTREE, "jsonb_ops"),
    family(4034, HASH, "jsonb_ops"),
    family(4036, GIN, "jsonb_ops"),
    family(4037, GIN, "jsonb_path_ops"),
    family(4054, BRIN, "integer_minmax_ops"),
    family(4055, BRIN, "numeric_minmax_ops"),
    family(4056, BRIN, "text_minmax_ops"),
    family(4058, BRIN, "timetz_minmax_ops"),
    family(4059, BRIN, "datetime_minmax_ops"),
    family(4062, BRIN, "char_minmax_ops"),
    family(4064, BRIN, "bytea_minmax_ops"),
    family(4065, BRIN, "name_minmax_ops"),
    family(4068, BRIN, "oid_minmax_ops"),
    family(4069, BRIN, "tid_minmax_ops"),
    family(4070, BRIN, "float_minmax_ops"),
    family(4074, BRIN, "macaddr_minmax_ops"),
    family(4075, BRIN, "network_minmax_ops"),
    family(4076, BRIN, "bpchar_minmax_ops"),
    family(4077, BRIN, "time_minmax_ops"),
    family(4078, BRIN, "interval_minmax_ops"),
    family(4079, BRIN, "bit_minmax_ops"),
    family(4080, BRIN, "varbit_minmax_ops"),
    family(4081, BRIN, "uuid_minmax_ops"),
    family(4082, BRIN, "pg_lsn_minmax_ops"),
    family(4102, BRIN, "network_inclusion_ops"),
    family(4103, BRIN, "range_inclusion_ops"),
    family(4104, BRIN, "box_inclusion_ops"),
    family(4109, BRIN, "macaddr8_minmax_ops"),
    family(4199, BTREE, "multirange_ops"),
    family(4225, HASH, "multirange_ops"),
    family(4572, BRIN, "integer_bloom_ops"),
    family(4573, BRIN, "text_bloom_ops"),
    family(4574, BRIN, "numeric_bloom_ops"),
    family(4575, BRIN, "timetz_bloom_ops"),
    family(4576, BRIN, "datetime_bloom_ops"),
    family(4577, BRIN, "char_bloom_ops"),
    family(4578, BRIN, "bytea_bloom_ops"),
    family(4579, BRIN, "name_bloom_ops"),
    family(4580, BRIN, "oid_bloom_ops"),
    family(4581, BRIN, "tid_bloom_ops"),
    family(4582, BRIN, "float_bloom_ops"),
    family(4583, BRIN, "macaddr_bloom_ops"),
    family(4584, BRIN, "macaddr8_bloom_ops"),
    family(4585, BRIN, "network_bloom_ops"),
    family(4586, BRIN, "bpchar_bloom_ops"),
    family(4587, BRIN, "time_bloom_ops"),
    family(4588, BRIN, "interval_bloom_ops"),
    family(4589, BRIN, "uuid_bloom_ops"),
    family(4590, BRIN, "pg_lsn_bloom_ops"),
    family(4602, BRIN, "integer_minmax_multi_ops"),
    family(4603, BRIN, "numeric_minmax_multi_ops"),
    family(4604, BRIN, "timetz_minmax_multi_ops"),
    family(4605, BRIN, "datetime_minmax_multi_ops"),
    family(4606, BRIN, "oid_minmax_multi_ops"),
    family(4607, BRIN, "tid_minmax_multi_ops"),
    family(4608, BRIN, "float_minmax_multi_ops"),
    family(4609, BRIN, "macaddr_minmax_multi_ops"),
    family(4610, BRIN, "macaddr8_minmax_multi_ops"),
    family(4611, BRIN, "network_minmax_multi_ops"),
    family(4612, BRIN, "time_minmax_multi_ops"),
    family(4613, BRIN, "interval_minmax_multi_ops"),
    family(4614, BRIN, "uuid_minmax_multi_ops"),
    family(4615, BRIN, "pg_lsn_minmax_multi_ops"),
    family(5000, SPGIST, "box_ops"),
    family(5008, SPGIST, "poly_ops"),
    family(5032, HASH, "xid8_ops"),
    family(5067, BTREE, "xid8_ops"),
    family(6158, GIST, "multirange_ops"),
    family(6194, HASH, "record_ops"),
];
