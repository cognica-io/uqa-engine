//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` large object operations and privilege inquiries.

use super::{strict_scalar, BuiltinRoutineCatalogEntry};

const fn operation(
    oid: i64,
    name: &'static str,
    source: &'static str,
    args: &'static [i64],
    result: i64,
) -> BuiltinRoutineCatalogEntry {
    BuiltinRoutineCatalogEntry {
        source,
        parallel: "u",
        ..strict_scalar(oid, name, args, result, "v", false)
    }
}

const fn inquiry(
    oid: i64,
    source: &'static str,
    args: &'static [i64],
) -> BuiltinRoutineCatalogEntry {
    BuiltinRoutineCatalogEntry {
        source,
        ..strict_scalar(oid, "has_largeobject_privilege", args, 16, "s", false)
    }
}

pub(super) const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
    operation(715, "lo_create", "be_lo_create", &[26], 26),
    operation(952, "lo_open", "be_lo_open", &[26, 23], 23),
    operation(953, "lo_close", "be_lo_close", &[23], 23),
    operation(954, "loread", "be_loread", &[23, 23], 17),
    operation(955, "lowrite", "be_lowrite", &[23, 17], 23),
    operation(956, "lo_lseek", "be_lo_lseek", &[23, 23, 23], 23),
    operation(957, "lo_creat", "be_lo_creat", &[23], 26),
    operation(958, "lo_tell", "be_lo_tell", &[23], 23),
    operation(964, "lo_unlink", "be_lo_unlink", &[26], 23),
    operation(1004, "lo_truncate", "be_lo_truncate", &[23, 23], 23),
    operation(3170, "lo_lseek64", "be_lo_lseek64", &[23, 20, 23], 20),
    operation(3171, "lo_tell64", "be_lo_tell64", &[23], 20),
    operation(3172, "lo_truncate64", "be_lo_truncate64", &[23, 20], 23),
    operation(3457, "lo_from_bytea", "be_lo_from_bytea", &[26, 17], 26),
    operation(3458, "lo_get", "be_lo_get", &[26], 17),
    operation(3459, "lo_get", "be_lo_get_fragment", &[26, 20, 23], 17),
    operation(3460, "lo_put", "be_lo_put", &[26, 20, 17], 2278),
    inquiry(6348, "has_largeobject_privilege_name_id", &[19, 26, 25]),
    inquiry(6349, "has_largeobject_privilege_id", &[26, 25]),
    inquiry(6350, "has_largeobject_privilege_id_id", &[26, 26, 25]),
];
