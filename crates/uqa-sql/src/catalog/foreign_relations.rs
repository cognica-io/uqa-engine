//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` foreign catalog row descriptors, shared by relation and type projection.

use super::{
    schema_production::CatalogColumnType::{self, Array, Inline},
    VirtualRelation,
};
use crate::ColumnType;

pub use super::SystemCatalogDescriptor as ForeignCatalogDescriptor;

pub const FOREIGN_CATALOGS: &[ForeignCatalogDescriptor] = &[
    *VirtualRelation::PgForeignServer.row_descriptor().unwrap(),
    *VirtualRelation::PgForeignDataWrapper
        .row_descriptor()
        .unwrap(),
    *VirtualRelation::PgForeignTable.row_descriptor().unwrap(),
];

pub(super) fn visit_columns(
    relation: VirtualRelation,
    visit: &mut dyn FnMut(&'static str, CatalogColumnType),
) {
    use ColumnType::{AclItem, Name, Oid, Text};
    macro_rules! columns {
        ($($name:literal => $ty:expr),* $(,)?) => {{ $(visit($name, $ty);)* }};
    }
    match relation {
        VirtualRelation::PgForeignDataWrapper => columns![
            "oid" => Inline(Oid), "fdwname" => Inline(Name), "fdwowner" => Inline(Oid),
            "fdwhandler" => Inline(Oid), "fdwvalidator" => Inline(Oid),
            "fdwacl" => Array(AclItem), "fdwoptions" => Array(Text),
        ],
        VirtualRelation::PgForeignServer => columns![
            "oid" => Inline(Oid), "srvname" => Inline(Name), "srvowner" => Inline(Oid),
            "srvfdw" => Inline(Oid), "srvtype" => Inline(Text), "srvversion" => Inline(Text),
            "srvacl" => Array(AclItem), "srvoptions" => Array(Text),
        ],
        VirtualRelation::PgForeignTable => columns![
            "ftrelid" => Inline(Oid), "ftserver" => Inline(Oid), "ftoptions" => Array(Text),
        ],
        VirtualRelation::PgUserMapping => columns![
            "oid" => Inline(Oid), "umuser" => Inline(Oid), "umserver" => Inline(Oid),
            "umoptions" => Array(Text),
        ],
        VirtualRelation::PgUserMappings => columns![
            "umid" => Inline(Oid), "srvid" => Inline(Oid), "srvname" => Inline(Name),
            "umuser" => Inline(Oid), "usename" => Inline(Name), "umoptions" => Array(Text),
        ],
        _ => unreachable!("foreign catalog descriptor"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_catalog_descriptors_match_postgresql() {
        let reference: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/parity/pg18/foreign_catalog_oracle.expected.json"
        )))
        .unwrap();
        let expected = reference["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|case| case["id"] == "column_types")
            .unwrap()["results"][0]["rows"]
            .clone();
        let mut rows = Vec::new();
        for descriptor in FOREIGN_CATALOGS {
            assert!(descriptor.relation.accepts_row_lock());
            for (index, (name, ty)) in descriptor.relation.schema().into_iter().enumerate() {
                rows.push(vec![
                    descriptor.relation.oid().to_string(),
                    (index + 1).to_string(),
                    name,
                    crate::catalog::type_metadata::pg_type_oid(&ty).to_string(),
                    if descriptor.attribute_is_required(index) {
                        "t"
                    } else {
                        "f"
                    }
                    .to_owned(),
                    "f".into(),
                ]);
            }
        }
        assert_eq!(serde_json::json!(rows), expected);
    }
}
