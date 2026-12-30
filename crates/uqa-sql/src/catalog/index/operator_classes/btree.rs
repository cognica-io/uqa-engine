//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Built-in B-tree class identities and default selection for resolved SQL types.

use crate::{catalog::builtin_routines::AGEIndexFamily, ColumnType};

pub(super) mod binding;
pub use binding::BoundBTreeOperatorClass;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinBTreeOperatorClass {
    pub oid: u32,
    pub name: &'static str,
    pub schema: &'static str,
    pub default: bool,
    pub family_oid: u32,
    pub input_type_oid: u32,
    pub comparison_oid: u32,
    key_type_oid: Option<u32>,
}

/// Interpretation of the selected built-in support procedure, independently of the declared subtype.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinBTreeComparison {
    Native,
    Pattern,
    RecordImage,
}

pub(super) fn ordering_strategy(descending: bool) -> i16 {
    use pg_query::protobuf::CompareType;
    let direction = if descending {
        CompareType::CompareGt
    } else {
        CompareType::CompareLt
    };
    i16::try_from(direction as i32 - 1).expect("B-tree comparison strategy")
}

impl BuiltinBTreeOperatorClass {
    /// The equality operator the class's family declares for these input types.
    pub(crate) fn equality_operator(&self, left_type: u32, right_type: u32) -> Option<u32> {
        use super::super::operator_families::{search_operator, BTREE_EQUAL_STRATEGY};
        search_operator(self.family_oid, left_type, right_type, BTREE_EQUAL_STRATEGY)
    }

    /// The default ascending or descending sort operator from this class's B-tree family.
    pub(crate) fn ordering_operator(&self, descending: bool) -> Option<u32> {
        use super::super::operator_families::search_operator;
        let strategy = ordering_strategy(descending);
        search_operator(
            self.family_oid,
            self.input_type_oid,
            self.input_type_oid,
            strategy,
        )
    }

    /// The alternate key type declared by this operator class in `pg_opclass`.
    pub const fn storage_type_oid(self) -> Option<u32> {
        self.key_type_oid
    }

    pub fn comparison_kind(&self) -> BuiltinBTreeComparison {
        match self.comparison_oid {
            2166 | 2180 => BuiltinBTreeComparison::Pattern,
            3187 => BuiltinBTreeComparison::RecordImage,
            _ => BuiltinBTreeComparison::Native,
        }
    }
}

/// Built-in catalog metadata, not an assertion that an arbitrary class has an executable UQA comparator or exact-key implementation.
pub fn builtin_btree_operator_classes() -> &'static [BuiltinBTreeOperatorClass] {
    &CLASSES
}

pub fn builtin_btree_operator_class(oid: u32) -> Option<&'static BuiltinBTreeOperatorClass> {
    CLASSES.iter().find(|class| class.oid == oid)
}

/// Select `PostgreSQL`'s built-in default class for the resolved type. Alias and generic-class binding preserve their declared type separately. UQA vector/tensor ordering has no `PostgreSQL` class identity.
pub fn default_btree_operator_class(ty: &ColumnType) -> Option<&'static BuiltinBTreeOperatorClass> {
    use crate::catalog::type_metadata::{pg_type_oid, polymorphic_operator_input};
    let declared = crate::type_resolution::base_type(ty);
    let family = polymorphic_operator_input(declared);
    let input = match declared {
        ColumnType::Named(_)
        | ColumnType::Xid
        | ColumnType::CommandId
        | ColumnType::Void
        | ColumnType::RefCursor
        | ColumnType::JSON
        | ColumnType::PgNodeTree
        | ColumnType::Statistics(_)
        | ColumnType::ACLItem
        | ColumnType::Vector(_)
        | ColumnType::Tensor(_) => return None,
        ColumnType::Varchar(_) => &ColumnType::Text,
        ColumnType::Composite(_) => &ColumnType::Record,
        // oidvector has a dedicated class despite also accepting array operators.
        ColumnType::OidVector => declared,
        ColumnType::Regproc
        | ColumnType::Regprocedure
        | ColumnType::Regoper
        | ColumnType::Regoperator
        | ColumnType::Regclass
        | ColumnType::Regnamespace
        | ColumnType::Regcollation
        | ColumnType::Regconfig
        | ColumnType::Regdictionary
        | ColumnType::Regrole
        | ColumnType::Regtype => &ColumnType::Oid,
        _ => family.as_ref().unwrap_or(declared),
    };
    let input_type_oid = u32::try_from(pg_type_oid(input)).ok()?;
    CLASSES
        .iter()
        .find(|class| class.default && class.input_type_oid == input_type_oid)
}

const fn class(
    oid: u32,
    name: &'static str,
    default: bool,
    family_oid: u32,
    input_type_oid: u32,
) -> BuiltinBTreeOperatorClass {
    BuiltinBTreeOperatorClass {
        oid,
        name,
        schema: crate::catalog::PG_CATALOG_SCHEMA,
        default,
        family_oid,
        input_type_oid,
        key_type_oid: None,
        comparison_oid: super::super::operator_families::btree_comparison_oid(
            family_oid,
            input_type_oid,
        ),
    }
}

const fn age_class(family: AGEIndexFamily) -> BuiltinBTreeOperatorClass {
    BuiltinBTreeOperatorClass {
        oid: family.class_oid(),
        name: family.name,
        schema: crate::catalog::AG_CATALOG_SCHEMA,
        default: true,
        family_oid: family.family_oid(),
        input_type_oid: family.input.oid(),
        key_type_oid: None,
        comparison_oid: family.primary_oid(),
    }
}

const CLASSES: [BuiltinBTreeOperatorClass; 46] = [
    age_class(AGEIndexFamily::GRAPH_ID),
    age_class(AGEIndexFamily::VALUE),
    class(1978, "int4_ops", true, 1976, 23),
    class(1979, "int2_ops", true, 1976, 21),
    class(1981, "oid_ops", true, 1989, 26),
    class(3122, "date_ops", true, 434, 1082),
    class(3123, "float8_ops", true, 1970, 701),
    class(3124, "int8_ops", true, 1976, 20),
    class(3125, "numeric_ops", true, 1988, 1700),
    class(3126, "text_ops", true, 1994, 25),
    class(3127, "timestamptz_ops", true, 434, 1184),
    class(3128, "timestamp_ops", true, 434, 1114),
    class(4217, "text_pattern_ops", false, 2095, 25),
    class(4218, "varchar_pattern_ops", false, 2095, 25),
    class(4219, "bpchar_pattern_ops", false, 2097, 1042),
    class(10000, "array_ops", true, 397, 2277),
    class(10002, "bit_ops", true, 423, 1560),
    class(10003, "bool_ops", true, 424, 16),
    class(10004, "bpchar_ops", true, 426, 1042),
    class(10006, "bytea_ops", true, 428, 17),
    class(10007, "char_ops", true, 429, 18),
    class(10009, "cidr_ops", false, 1974, 869),
    class(10012, "float4_ops", true, 1970, 700),
    class(10015, "inet_ops", true, 1974, 869),
    class(10022, "interval_ops", true, 1982, 1186),
    class(10024, "macaddr_ops", true, 1984, 829),
    class(10026, "macaddr8_ops", true, 3371, 774),
    BuiltinBTreeOperatorClass {
        key_type_oid: Some(crate::ast::ExpressionPseudoType::CString as u32),
        ..class(10028, "name_ops", true, 1994, 19)
    },
    class(10032, "oidvector_ops", true, 1991, 30),
    class(10034, "record_ops", true, 2994, 2249),
    class(10036, "record_image_ops", false, 3194, 2249),
    class(10038, "time_ops", true, 1996, 1083),
    class(10041, "timetz_ops", true, 2000, 1266),
    class(10043, "varbit_ops", true, 2002, 1562),
    class(10044, "varchar_ops", false, 1994, 25),
    class(10047, "money_ops", true, 2099, 790),
    class(10050, "tid_ops", true, 2789, 27),
    class(10053, "xid8_ops", true, 5067, 5069),
    class(10065, "uuid_ops", true, 2968, 2950),
    class(10067, "pg_lsn_ops", true, 3253, 3220),
    class(10069, "enum_ops", true, 3522, 3500),
    class(10071, "tsvector_ops", true, 3626, 3614),
    class(10074, "tsquery_ops", true, 3683, 3615),
    class(10076, "range_ops", true, 3901, 3831),
    class(10080, "multirange_ops", true, 4199, 4537),
    class(10088, "jsonb_ops", true, 4033, 3802),
];

#[cfg(test)]
mod tests;
