//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project the same privilege inquiry overloads the SQL binder selects.

use super::{strict_scalar, BuiltinRoutineCatalogEntry};
use uqa_sql::catalog::security::privilege_inquiries::{InquiryOverload, ObjectPrivilegeFunction};

const fn entry(
    function: ObjectPrivilegeFunction,
    overload: InquiryOverload,
) -> BuiltinRoutineCatalogEntry {
    BuiltinRoutineCatalogEntry {
        source: overload.source,
        ..strict_scalar(
            overload.oid,
            function.name(),
            overload.argument_oids,
            16,
            "s",
            false,
        )
    }
}

const fn entries(function: ObjectPrivilegeFunction) -> [BuiltinRoutineCatalogEntry; 3] {
    let overloads = function.overloads();
    let mut rows = [entry(function, overloads[0]); 3];
    let mut index = 1;
    while index < rows.len() {
        rows[index] = entry(function, overloads[index]);
        index += 1;
    }
    rows
}

pub(super) const LARGE_OBJECT: [BuiltinRoutineCatalogEntry; 3] =
    entries(ObjectPrivilegeFunction::LargeObject);
pub(super) const PARAMETER: [BuiltinRoutineCatalogEntry; 3] =
    entries(ObjectPrivilegeFunction::Parameter);
