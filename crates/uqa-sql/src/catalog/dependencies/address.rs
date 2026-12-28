//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A catalog object as `PostgreSQL`'s `ObjectAddress` names it.

use std::cmp::Ordering;

/// `pg_class`: relations, and with a column number, their columns.
pub const RELATION_CLASS: u32 = 1259;
/// `pg_type`.
pub const TYPE_CLASS: u32 = 1247;
/// `pg_enum` labels.
pub const ENUM_CLASS: u32 = 3501;
/// `pg_proc`.
pub const PROCEDURE_CLASS: u32 = 1255;
/// `pg_aggregate`.
pub const AGGREGATE_CLASS: u32 = 2600;
/// `pg_statistic`.
pub const STATISTIC_CLASS: u32 = 2619;
pub const STATISTIC_EXT_CLASS: u32 = 3381;
/// `pg_init_privs`.
pub const INIT_PRIVS_CLASS: u32 = 3394;
/// `pg_cast`.
pub const CAST_CLASS: u32 = 2605;
pub const OPCLASS_CLASS: u32 = 2616;
/// `pg_operator`.
pub const OPERATOR_CLASS: u32 = 2617;
/// `pg_opfamily`.
pub const OPFAMILY_CLASS: u32 = 2753;
/// `pg_constraint`.
pub const CONSTRAINT_CLASS: u32 = 2606;
/// `pg_attrdef`: column defaults and generation expressions.
pub const ATTRIBUTE_DEFAULT_CLASS: u32 = 2604;
/// `pg_policy`.
pub const POLICY_CLASS: u32 = 3256;
/// `pg_rewrite`.
pub const REWRITE_CLASS: u32 = 2618;
/// `pg_transform`.
pub const TRANSFORM_CLASS: u32 = 3576;
pub const TEXT_SEARCH_CONFIG_CLASS: u32 = 3602;
pub const TEXT_SEARCH_DICTIONARY_CLASS: u32 = 3600;
pub const TEXT_SEARCH_PARSER_CLASS: u32 = 3601;
pub const TEXT_SEARCH_TEMPLATE_CLASS: u32 = 3764;
/// `pg_trigger`.
pub const TRIGGER_CLASS: u32 = 2620;
/// `pg_namespace`.
pub const NAMESPACE_CLASS: u32 = 2615;
/// `pg_default_acl`.
pub const DEFAULT_ACL_CLASS: u32 = 826;
/// `pg_parameter_acl`, shared by all databases.
pub const PARAMETER_ACL_CLASS: u32 = 6243;
/// `pg_collation`.
pub const COLLATION_CLASS: u32 = 3456;
/// `pg_language`.
pub const LANGUAGE_CLASS: u32 = 2612;
/// `pg_extension`.
pub const EXTENSION_CLASS: u32 = 3079;
/// UQA model instances have their own address space outside the `PostgreSQL` catalogs.
pub const MODEL_INSTANCE_CLASS: u32 = u32::from_be_bytes(*b"UQMI");
pub const MODEL_STATISTICS_CLASS: u32 = u32::from_be_bytes(*b"UQMS");
/// `pg_authid`: roles, which every database shares.
pub const ROLE_CLASS: u32 = 1260;
/// `pg_auth_members`: role memberships, which every database shares.
pub const ROLE_MEMBERSHIP_CLASS: u32 = 1261;
/// `pg_foreign_data_wrapper`.
pub const FOREIGN_WRAPPER_CLASS: u32 = 2328;

/// `pg_foreign_server`.
pub const FOREIGN_SERVER_CLASS: u32 = 1417;
pub const USER_MAPPING_CLASS: u32 = 1418;
/// `pg_database`, which every database shares.
pub const DATABASE_CLASS: u32 = 1262;
/// `pg_tablespace`.
pub const TABLESPACE_CLASS: u32 = 1213;
/// `pg_subscription`.
pub const SUBSCRIPTION_CLASS: u32 = 6100;
/// `pg_replication_origin`.
pub const REPLICATION_ORIGIN_CLASS: u32 = 6000;
/// `pg_publication`.
pub const PUBLICATION_CLASS: u32 = 6104;
/// `pg_publication_rel`.
pub const PUBLICATION_RELATION_CLASS: u32 = 6106;
/// `pg_publication_namespace`.
pub const PUBLICATION_NAMESPACE_CLASS: u32 = 6237;
/// `pg_event_trigger`.
pub const EVENT_TRIGGER_CLASS: u32 = 3466;
/// `pg_largeobject`, the class of a large object even though its owner is in `pg_largeobject_metadata`.
pub const LARGE_OBJECT_CLASS: u32 = 2613;

/// The catalog holding an object's row, the row's OID, and for a column of a relation its column number; zero names the whole object.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct ObjectAddress {
    pub class_id: u32,
    pub object_id: u32,
    pub sub_id: i32,
}

impl crate::catalog::named_definitions::sealed::Key for ObjectAddress {}
impl crate::catalog::named_definitions::DefinitionKey for ObjectAddress {
    type View = Self;

    fn payload_bytes(&self) -> usize {
        0
    }
}

impl ObjectAddress {
    #[must_use]
    pub const fn whole(class_id: u32, object_id: u32) -> Self {
        Self {
            class_id,
            object_id,
            sub_id: 0,
        }
    }

    /// Catalog that owns the object referenced by a constant of this OID alias type.
    pub fn oid_alias_class(ty: &crate::ColumnType) -> Option<u32> {
        use crate::ColumnType;
        match ty {
            ColumnType::Regclass => Some(RELATION_CLASS),
            ColumnType::Regtype => Some(TYPE_CLASS),
            ColumnType::Regproc | ColumnType::Regprocedure => Some(PROCEDURE_CLASS),
            ColumnType::Regoper | ColumnType::Regoperator => Some(OPERATOR_CLASS),
            ColumnType::Regnamespace => Some(NAMESPACE_CLASS),
            ColumnType::Regcollation => Some(COLLATION_CLASS),
            ColumnType::Regconfig => Some(TEXT_SEARCH_CONFIG_CLASS),
            ColumnType::Regdictionary => Some(TEXT_SEARCH_DICTIONARY_CLASS),
            _ => None,
        }
    }

    /// A column of a relation.
    #[must_use]
    pub const fn column(relation: u32, column_number: i32) -> Self {
        Self {
            class_id: RELATION_CLASS,
            object_id: relation,
            sub_id: column_number,
        }
    }

    /// The whole object this address, or one of its columns, belongs to.
    #[must_use]
    pub const fn whole_object(self) -> Self {
        Self::whole(self.class_id, self.object_id)
    }

    pub(super) const fn same_object(self, other: Self) -> bool {
        self.class_id == other.class_id && self.object_id == other.object_id
    }

    /// Distinct references of one expression in catalog dependency order. A reference to an
    /// individual column supersedes a whole-object reference to the same relation.
    pub fn distinct_references(mut addresses: Vec<Self>) -> Vec<Self> {
        addresses.sort_unstable_by(Self::deletion_order);
        let mut distinct: Vec<Self> = Vec::with_capacity(addresses.len());
        for address in addresses {
            if let Some(prior) = distinct
                .last_mut()
                .filter(|prior| prior.same_object(address))
            {
                if prior.sub_id == address.sub_id {
                    continue;
                }
                if prior.sub_id == 0 {
                    *prior = address;
                    continue;
                }
            }
            distinct.push(address);
        }
        distinct
    }

    /// `object_address_comparator`: newer objects, by descending OID, come first, then catalog and column in ascending order with the whole object before its columns.
    pub(super) fn deletion_order(&self, other: &Self) -> Ordering {
        other
            .object_id
            .cmp(&self.object_id)
            .then(self.class_id.cmp(&other.class_id))
            .then(
                self.sub_id
                    .cast_unsigned()
                    .cmp(&other.sub_id.cast_unsigned()),
            )
    }
}
