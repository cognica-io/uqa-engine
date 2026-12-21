//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog-only argument and result types used by routines and handlers.

use super::{schema_oid, PgTypeCatalogMetadata, PgTypeRoutineOids};

pub(super) fn metadata() -> impl Iterator<Item = PgTypeCatalogMetadata<'static>> {
    let handlers = [
        (269, "table_am_handler", 267, 268),
        (325, "index_am_handler", 326, 327),
        (3115, "fdw_handler", 3116, 3117),
    ]
    .into_iter()
    .map(|(oid, name, input, output)| {
        (
            oid, name, 4, true, "p", "P", 0, 0, input, output, 0, 0, "i", "p",
        )
    });
    let internal_types = [(
        2281, "internal", 8, true, "p", "P", 0, 0, 2304, 2305, 0, 0, "d", "p",
    )];
    handlers.chain(internal_types).map(
        |(
            oid,
            name,
            len,
            by_value,
            kind,
            category,
            element_oid,
            array_oid,
            input,
            output,
            receive,
            send,
            align,
            storage,
        )| {
            PgTypeCatalogMetadata {
                oid,
                name: name.into(),
                namespace_oid: schema_oid("pg_catalog"),
                len,
                by_value,
                kind,
                category,
                preferred: false,
                delimiter: ",",
                relation_oid: 0,
                subscript: if element_oid == 0 {
                    0
                } else {
                    uqa_sql::catalog::type_metadata::ARRAY_SUBSCRIPT_HANDLER
                },
                element_oid,
                array_oid,
                routines: PgTypeRoutineOids {
                    input,
                    output,
                    receive,
                    send,
                    modifier_input: 0,
                    modifier_output: 0,
                    analyze: if element_oid == 0 { 0 } else { 3816 },
                },
                align,
                storage,
                base_oid: 0,
                type_modifier: -1,
                collation_oid: 0,
            }
        },
    )
}
