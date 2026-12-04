//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project the same privilege inquiry overloads the SQL binder selects.

use super::{strict_scalar, BuiltinRoutineCatalogEntry};
use uqa_sql::catalog::security::privilege_inquiries::{InquiryOverload, ObjectPrivilegeFunction};

pub(super) const fn entry(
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
