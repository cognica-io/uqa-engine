//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Index operator class selection for resolved SQL types.

use crate::{ColumnType, SQLError};

mod btree;
mod catalog;
mod comparison;
mod hashing;
pub use comparison::{compare_procedure, BTreeComparator};
pub use hashing::{hash_with_procedure, invoke_hash, HashSupport};
mod selection;
pub use btree::{
    builtin_btree_operator_class, builtin_btree_operator_classes, default_btree_operator_class,
    BoundBTreeOperatorClass, BuiltinBTreeComparison, BuiltinBTreeOperatorClass,
};
pub use catalog::{builtin_operator_classes, BuiltinOperatorClass};
pub use selection::{ClassSelection, DefaultBTreeOperators};

/// Resolve default B-tree capability using the shared class identities. Domains use their base class; generic arrays and records do not require a scalar class for every element or field. UQA vectors and tensors retain their native ordering capability.
pub fn has_default_btree_operator_class(ty: &ColumnType) -> bool {
    uses_native_ordering(ty) || default_btree_operator_class(ty).is_some()
}

fn uses_native_ordering(ty: &ColumnType) -> bool {
    matches!(
        crate::type_resolution::base_type(ty),
        ColumnType::Vector(_) | ColumnType::Tensor(_)
    )
}

/// A scalar without a B-tree class can still supply equality through its
/// default hash class. Domains use the base type's operator classes.
pub fn has_default_hash_operator_class(ty: &ColumnType) -> bool {
    let ty = crate::type_resolution::base_type(ty);
    let oid = crate::catalog::type_metadata::pg_type_oid(ty);
    builtin_operator_classes().any(|class| {
        class.default
            && class.method == crate::catalog::access_methods::HASH.oid.0
            && i64::from(class.input) == oid
    })
}

/// Validate default B-tree selection while retaining the declared type's visible name in diagnostics, including a domain whose base has no class.
pub fn require_default_btree_operator_class(ty: &ColumnType) -> Result<(), SQLError> {
    require_default_key_class(ty, crate::catalog::access_methods::BTREE)
}

/// Resolve the semantic class before selecting a physical builder. Inverted
/// and vector methods bind their own handler-specific keys separately.
pub(crate) fn require_default_key_class(
    ty: &ColumnType,
    method: crate::catalog::access_methods::AccessMethod,
) -> Result<(), SQLError> {
    use crate::catalog::{casts::Casts, index::operator_families::declared::IndexSupport};
    IndexSupport::default()
        .default_key_class(method, ty, &Casts::default())
        .map(|_| ())
}

pub(crate) fn missing_operator_class(type_name: &str, access_method: &str) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "42704".into(),
        message: format!(
            "data type {type_name} has no default operator class for access method \"{access_method}\""
        ),
        detail: None,
        hint: Some(
            "You must specify an operator class for the index or define a default operator class for the data type."
                .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn domain(base: ColumnType) -> ColumnType {
        ColumnType::Domain {
            schema: "opclass299".into(),
            name: "json_domain".into(),
            oid: 80_001,
            array_oid: Some(80_002),
            collation_oid: None,
            base: Box::new(base),
        }
    }

    #[test]
    fn default_btree_classes_match_independent_pg18_key_declarations() {
        let reference: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../tests/parity/pg18/default_btree_operator_class_oracle.expected.json"
        ))
        .unwrap();
        let _scope = crate::ast::TypeDisplayScope::enter(&["opclass299".into()]);
        for (id, ty) in [
            ("json_unique", ColumnType::JSON),
            ("domain_unique", domain(ColumnType::JSON)),
            ("xid_table", ColumnType::Xid),
            ("refcursor_table", ColumnType::RefCursor),
            ("aclitem_table", ColumnType::ACLItem),
            ("jsonb_index", ColumnType::JSONB),
            ("array_index", ColumnType::Array(Box::new(ColumnType::JSON))),
            ("composite_index", ColumnType::Record),
            ("int2vector_table", ColumnType::Int2Vector),
            ("oidvector_table", ColumnType::OidVector),
            ("alias_table", ColumnType::Regclass),
            ("character_table", ColumnType::InternalChar),
        ] {
            let expected = &reference["cases"]
                .as_array()
                .unwrap()
                .iter()
                .find(|case| case["id"] == id)
                .unwrap()["error"];
            let actual = require_default_btree_operator_class(&ty)
                .err()
                .map(|error| {
                    serde_json::json!({
                        "sqlstate": error.sqlstate(),
                        "message": error.to_string(),
                        "detail": error.detail(),
                        "hint": error.hint(),
                    })
                });
            assert_eq!(serde_json::to_value(actual).unwrap(), *expected, "{id}");
        }
    }

    #[test]
    fn missing_base_class_keeps_the_visible_domain_identity() {
        let ty = domain(domain(ColumnType::JSON));
        let _scope = crate::ast::TypeDisplayScope::enter(&["public".into()]);
        assert_eq!(
            require_default_btree_operator_class(&ty).unwrap_err().to_string(),
            "data type opclass299.json_domain has no default operator class for access method \"btree\""
        );
        for ty in [ColumnType::Vector(3), ColumnType::Tensor(3)] {
            require_default_btree_operator_class(&ty).unwrap();
        }
    }

    #[test]
    fn non_btree_classes_use_the_declared_method_and_coercible_input() {
        use crate::{
            ast::RangeSubtype,
            catalog::{
                access_methods::{BRIN, GIST, HASH, SPGIST},
                casts::Casts,
                index::operator_families::declared::IndexSupport,
            },
        };

        // PostgreSQL 18.4 pg_index.indclass, including polymorphic range
        // classes and implicit binary coercion from varchar to text.
        let support = IndexSupport::default();
        let casts = Casts::default();
        for (method, ty, name) in [
            (BRIN, ColumnType::Integer, "int4_minmax_ops"),
            (
                BRIN,
                ColumnType::Range(RangeSubtype::Integer),
                "range_inclusion_ops",
            ),
            (GIST, ColumnType::Range(RangeSubtype::Integer), "range_ops"),
            (HASH, ColumnType::Range(RangeSubtype::Integer), "range_ops"),
            (HASH, ColumnType::Varchar(Some(8)), "text_ops"),
            (SPGIST, ColumnType::Varchar(Some(8)), "text_ops"),
        ] {
            let selected = support.default_key_class(method, &ty, &casts).unwrap();
            let class = builtin_operator_classes()
                .find(|class| class.method == method.oid.0 && class.name == name)
                .unwrap();
            assert_eq!(selected, Some(class.oid), "{} {name}", method.name);
            assert!(support
                .is_default_key_class(method, &ty, class.oid, &casts)
                .unwrap());
        }
    }

    #[test]
    fn missing_key_class_reports_the_method_before_builder_selection() {
        use crate::catalog::access_methods::{BRIN, GIST, HASH, SPGIST};
        for (method, ty) in [
            (GIST, ColumnType::Text),
            (SPGIST, ColumnType::Integer),
            (BRIN, ColumnType::JSON),
            (HASH, ColumnType::JSON),
        ] {
            let error = require_default_key_class(&ty, method).unwrap_err();
            assert_eq!(error.sqlstate(), Some("42704"), "{}", method.name);
            assert_eq!(
                error.to_string(),
                format!(
                    "data type {} has no default operator class for access method \"{}\"",
                    ty.display_name(),
                    method.name
                )
            );
        }
    }
}
