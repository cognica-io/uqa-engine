//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::BuiltinRoutineCatalogEntry;

pub const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
    BuiltinRoutineCatalogEntry {
        oid: 2311,
        name: "md5",
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: true,
        return_type: 25,
        argument_types: &[25],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "md5_text",
    },
    BuiltinRoutineCatalogEntry {
        oid: 2321,
        name: "md5",
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: true,
        return_type: 25,
        argument_types: &[17],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "md5_bytea",
    },
    BuiltinRoutineCatalogEntry {
        oid: 720,
        name: "octet_length",
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: false,
        return_type: 23,
        argument_types: &[17],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "byteaoctetlen",
    },
    BuiltinRoutineCatalogEntry {
        oid: 1374,
        name: "octet_length",
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: false,
        return_type: 23,
        argument_types: &[25],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "textoctetlen",
    },
    BuiltinRoutineCatalogEntry {
        oid: 1375,
        name: "octet_length",
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: false,
        return_type: 23,
        argument_types: &[1042],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "bpcharoctetlen",
    },
    BuiltinRoutineCatalogEntry {
        oid: 6339,
        name: "random",
        kind: "f",
        strict: true,
        volatility: "v",
        parallel: "r",
        leakproof: false,
        return_type: 23,
        argument_types: &[23, 23],
        argument_names: &["min", "max"],
        default_arguments: 0,
        argument_defaults: None,
        source: "int4random",
    },
    BuiltinRoutineCatalogEntry {
        oid: 6340,
        name: "random",
        kind: "f",
        strict: true,
        volatility: "v",
        parallel: "r",
        leakproof: false,
        return_type: 20,
        argument_types: &[20, 20],
        argument_names: &["min", "max"],
        default_arguments: 0,
        argument_defaults: None,
        source: "int8random",
    },
    BuiltinRoutineCatalogEntry {
        oid: 6341,
        name: "random",
        kind: "f",
        strict: true,
        volatility: "v",
        parallel: "r",
        leakproof: false,
        return_type: 1700,
        argument_types: &[1700, 1700],
        argument_names: &["min", "max"],
        default_arguments: 0,
        argument_defaults: None,
        source: "numeric_random",
    },
    BuiltinRoutineCatalogEntry {
        oid: 6382,
        name: "reverse",
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: false,
        return_type: 17,
        argument_types: &[17],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "bytea_reverse",
    },
    BuiltinRoutineCatalogEntry {
        oid: 3062,
        name: "reverse",
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: false,
        return_type: 25,
        argument_types: &[25],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "text_reverse",
    },
    BuiltinRoutineCatalogEntry {
        oid: 6330,
        name: "to_bin",
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: false,
        return_type: 25,
        argument_types: &[23],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "to_bin32",
    },
    BuiltinRoutineCatalogEntry {
        oid: 6331,
        name: "to_bin",
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: false,
        return_type: 25,
        argument_types: &[20],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "to_bin64",
    },
    BuiltinRoutineCatalogEntry {
        oid: 2089,
        name: "to_hex",
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: false,
        return_type: 25,
        argument_types: &[23],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "to_hex32",
    },
    BuiltinRoutineCatalogEntry {
        oid: 2090,
        name: "to_hex",
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: false,
        return_type: 25,
        argument_types: &[20],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "to_hex64",
    },
    BuiltinRoutineCatalogEntry {
        oid: 6332,
        name: "to_oct",
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: false,
        return_type: 25,
        argument_types: &[23],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "to_oct32",
    },
    BuiltinRoutineCatalogEntry {
        oid: 6333,
        name: "to_oct",
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: false,
        return_type: 25,
        argument_types: &[20],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "to_oct64",
    },
    BuiltinRoutineCatalogEntry {
        oid: 6342,
        name: "uuid_extract_timestamp",
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: true,
        return_type: 1184,
        argument_types: &[2950],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "uuid_extract_timestamp",
    },
    BuiltinRoutineCatalogEntry {
        oid: 6343,
        name: "uuid_extract_version",
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: true,
        return_type: 21,
        argument_types: &[2950],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "uuid_extract_version",
    },
    BuiltinRoutineCatalogEntry {
        oid: 3432,
        name: "gen_random_uuid",
        kind: "f",
        strict: true,
        volatility: "v",
        parallel: "s",
        leakproof: false,
        return_type: 2950,
        argument_types: &[],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "gen_random_uuid",
    },
    BuiltinRoutineCatalogEntry {
        oid: 6428,
        name: "uuidv4",
        kind: "f",
        strict: true,
        volatility: "v",
        parallel: "s",
        leakproof: false,
        return_type: 2950,
        argument_types: &[],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "gen_random_uuid",
    },
    BuiltinRoutineCatalogEntry {
        oid: 6429,
        name: "uuidv7",
        kind: "f",
        strict: true,
        volatility: "v",
        parallel: "s",
        leakproof: false,
        return_type: 2950,
        argument_types: &[],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "uuidv7",
    },
    BuiltinRoutineCatalogEntry {
        oid: 6430,
        name: "uuidv7",
        kind: "f",
        strict: true,
        volatility: "v",
        parallel: "s",
        leakproof: false,
        return_type: 2950,
        argument_types: &[1186],
        argument_names: &["shift"],
        default_arguments: 0,
        argument_defaults: None,
        source: "uuidv7_interval",
    },
    range_routine!(
        3922,
        "int4range_subdiff",
        true,
        701,
        [23, 23],
        "int4range_subdiff"
    ),
    range_routine!(
        3923,
        "int8range_subdiff",
        true,
        701,
        [20, 20],
        "int8range_subdiff"
    ),
    range_routine!(
        3924,
        "numrange_subdiff",
        true,
        701,
        [1700, 1700],
        "numrange_subdiff"
    ),
    range_routine!(
        3925,
        "daterange_subdiff",
        true,
        701,
        [1082, 1082],
        "daterange_subdiff"
    ),
    range_routine!(
        3929,
        "tsrange_subdiff",
        true,
        701,
        [1114, 1114],
        "tsrange_subdiff"
    ),
    range_routine!(
        3930,
        "tstzrange_subdiff",
        true,
        701,
        [1184, 1184],
        "tstzrange_subdiff"
    ),
    range_routine!(
        3840,
        "int4range",
        false,
        3904,
        [23, 23],
        "range_constructor2"
    ),
    range_routine!(
        3841,
        "int4range",
        false,
        3904,
        [23, 23, 25],
        "range_constructor3"
    ),
    range_routine!(
        3844,
        "numrange",
        false,
        3906,
        [1700, 1700],
        "range_constructor2"
    ),
    range_routine!(
        3845,
        "numrange",
        false,
        3906,
        [1700, 1700, 25],
        "range_constructor3"
    ),
    range_routine!(
        3933,
        "tsrange",
        false,
        3908,
        [1114, 1114],
        "range_constructor2"
    ),
    range_routine!(
        3934,
        "tsrange",
        false,
        3908,
        [1114, 1114, 25],
        "range_constructor3"
    ),
    range_routine!(
        3937,
        "tstzrange",
        false,
        3910,
        [1184, 1184],
        "range_constructor2"
    ),
    range_routine!(
        3938,
        "tstzrange",
        false,
        3910,
        [1184, 1184, 25],
        "range_constructor3"
    ),
    range_routine!(
        3941,
        "daterange",
        false,
        3912,
        [1082, 1082],
        "range_constructor2"
    ),
    range_routine!(
        3942,
        "daterange",
        false,
        3912,
        [1082, 1082, 25],
        "range_constructor3"
    ),
    range_routine!(
        3945,
        "int8range",
        false,
        3926,
        [20, 20],
        "range_constructor2"
    ),
    range_routine!(
        3946,
        "int8range",
        false,
        3926,
        [20, 20, 25],
        "range_constructor3"
    ),
];

use super::{bootstrap_routines_named, lookup_catalog_name};
use crate::ast::RangeFunctionOperation;

macro_rules! range_functions {
    ($($operation:ident => ($oid:literal, $name:literal, $strict:literal, $result:literal, $inputs:tt, $source:literal)),+ $(,)?) => {
        pub(super) const FUNCTIONS: &[BuiltinRoutineCatalogEntry] = &[
            $(range_routine!($oid, $name, $strict, $result, $inputs, $source),)+
        ];

        impl BuiltinRoutineCatalogEntry {
            pub(crate) const fn range_operation(&self) -> Option<RangeFunctionOperation> {
                match self.oid {
                    $($oid=>Some(RangeFunctionOperation::$operation),)+
                    _=>None
                }
            }
        }
    }
}

range_functions! {
    Lower => (3848, "lower", true, 2283, [3831], "range_lower"),
    Upper => (3849, "upper", true, 2283, [3831], "range_upper"),
    IsEmpty => (3850, "isempty", true, 16, [3831], "range_empty"),
    LowerInclusive => (3851, "lower_inc", true, 16, [3831], "range_lower_inc"),
    UpperInclusive => (3852, "upper_inc", true, 16, [3831], "range_upper_inc"),
    LowerInfinite => (3853, "lower_inf", true, 16, [3831], "range_lower_inf"),
    UpperInfinite => (3854, "upper_inf", true, 16, [3831], "range_upper_inf"),
    Merge => (4057, "range_merge", true, 3831, [3831, 3831], "range_merge"),
    Merge => (4228, "range_merge", true, 3831, [4537], "range_merge_from_multirange"),
    Lower => (4235, "lower", true, 2283, [4537], "multirange_lower"),
    Upper => (4236, "upper", true, 2283, [4537], "multirange_upper"),
    IsEmpty => (4237, "isempty", true, 16, [4537], "multirange_empty"),
    LowerInclusive => (4238, "lower_inc", true, 16, [4537], "multirange_lower_inc"),
    UpperInclusive => (4239, "upper_inc", true, 16, [4537], "multirange_upper_inc"),
    LowerInfinite => (4240, "lower_inf", true, 16, [4537], "multirange_lower_inf"),
    UpperInfinite => (4241, "upper_inf", true, 16, [4537], "multirange_upper_inf"),
    Multirange => (4298, "multirange", true, 4537, [3831], "multirange_constructor1"),
}

/// Resolve an unbound call at the catalog boundary. Both range shapes use the same operation.
pub(crate) fn range_operation(name: &str) -> Option<RangeFunctionOperation> {
    lookup_catalog_name(name, |local| {
        bootstrap_routines_named(local)
            .iter()
            .find_map(|entry| entry.range_operation())
    })
}

pub(super) const CONSTRUCTORS: &[BuiltinRoutineCatalogEntry] = &[
    range_routine!(
        4280,
        "int4multirange",
        true,
        4451,
        [],
        "multirange_constructor0"
    ),
    range_routine!(
        4281,
        "int4multirange",
        true,
        4451,
        [3904],
        "multirange_constructor1"
    ),
    range_routine!(
        4282,
        "int4multirange",
        true,
        4451,
        [3905],
        "multirange_constructor2"
    ),
    range_routine!(
        4283,
        "nummultirange",
        true,
        4532,
        [],
        "multirange_constructor0"
    ),
    range_routine!(
        4284,
        "nummultirange",
        true,
        4532,
        [3906],
        "multirange_constructor1"
    ),
    range_routine!(
        4285,
        "nummultirange",
        true,
        4532,
        [3907],
        "multirange_constructor2"
    ),
    range_routine!(
        4286,
        "tsmultirange",
        true,
        4533,
        [],
        "multirange_constructor0"
    ),
    range_routine!(
        4287,
        "tsmultirange",
        true,
        4533,
        [3908],
        "multirange_constructor1"
    ),
    range_routine!(
        4288,
        "tsmultirange",
        true,
        4533,
        [3909],
        "multirange_constructor2"
    ),
    range_routine!(
        4289,
        "tstzmultirange",
        true,
        4534,
        [],
        "multirange_constructor0"
    ),
    range_routine!(
        4290,
        "tstzmultirange",
        true,
        4534,
        [3910],
        "multirange_constructor1"
    ),
    range_routine!(
        4291,
        "tstzmultirange",
        true,
        4534,
        [3911],
        "multirange_constructor2"
    ),
    range_routine!(
        4292,
        "datemultirange",
        true,
        4535,
        [],
        "multirange_constructor0"
    ),
    range_routine!(
        4293,
        "datemultirange",
        true,
        4535,
        [3912],
        "multirange_constructor1"
    ),
    range_routine!(
        4294,
        "datemultirange",
        true,
        4535,
        [3913],
        "multirange_constructor2"
    ),
    range_routine!(
        4295,
        "int8multirange",
        true,
        4536,
        [],
        "multirange_constructor0"
    ),
    range_routine!(
        4296,
        "int8multirange",
        true,
        4536,
        [3926],
        "multirange_constructor1"
    ),
    range_routine!(
        4297,
        "int8multirange",
        true,
        4536,
        [3927],
        "multirange_constructor2"
    ),
];
