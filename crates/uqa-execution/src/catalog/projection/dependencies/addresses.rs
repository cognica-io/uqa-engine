//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The catalog objects that dependency addresses name, as the statements that remove them name them, and the addresses of objects a statement names.

use super::objects::{CatalogObjects, ConstraintOwner, MemberObject, RelationKind};
use uqa_core::RelationIdentity;
use uqa_sql::catalog::dependencies::{
    ObjectAddress, ATTRIBUTE_DEFAULT_CLASS, CONSTRAINT_CLASS, FOREIGN_SERVER_CLASS,
    FOREIGN_WRAPPER_CLASS, NAMESPACE_CLASS, POLICY_CLASS, PROCEDURE_CLASS, RELATION_CLASS,
    REWRITE_CLASS, TRIGGER_CLASS, TYPE_CLASS, USER_MAPPING_CLASS,
};

/// A user object of the catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogObject {
    Extension(u32),
    EventTrigger {
        name: String,
        oid: u32,
    },
    Relation {
        identity: RelationIdentity,
        kind: RelationKind,
        /// The table an index belongs to.
        table: Option<RelationIdentity>,
    },
    Column {
        relation: RelationIdentity,
        kind: RelationKind,
        name: String,
    },
    /// A standalone user-defined type.
    Type(u32),
    /// The explicit cast removed with its range declaration.
    RangeCast,
    IndexSupport(ObjectAddress),
    Operator(u32),
    Cast(uqa_sql::catalog::casts::CastKey),
    /// A generated array type, which is part of its element type.
    ArrayType {
        element: u32,
    },
    /// A relation's row type, which is part of the relation.
    RowType {
        relation: u32,
    },
    RelationConstraint {
        relation: RelationIdentity,
        kind: RelationKind,
        name: String,
        /// A `NOT NULL` constraint, which is a property of its column.
        not_null: bool,
    },
    DomainConstraint {
        domain: u32,
        name: String,
        not_null: bool,
    },
    ColumnDefault {
        relation: RelationIdentity,
        kind: RelationKind,
        column: String,
    },
    Routine {
        object_id: [u8; 16],
    },
    Rule {
        relation: RelationIdentity,
        kind: RelationKind,
        name: String,
    },
    Trigger {
        relation: RelationIdentity,
        kind: RelationKind,
        name: String,
    },
    Policy {
        relation: RelationIdentity,
        oid: u32,
    },
    Schema(String),
    Transform(uqa_sql::catalog::transforms::TransformKey),
    TextSearch(ObjectAddress),
    Collation(u32),
    Statistics(u32),
    Publication {
        oid: u32,
        member: Option<ObjectAddress>,
    },
    LargeObject(u32),
    DefaultACL(uqa_sql::catalog::security::default_acl::DefaultACLKey),
    UserMapping {
        key: uqa_sql::catalog::foreign_user_mapping::UserMappingKey,
        object_id: [u8; 16],
    },
    ForeignServer {
        name: String,
        object_id: [u8; 16],
    },
    ForeignWrapper {
        name: String,
        object_id: [u8; 16],
    },
}

/// A type the catalog defines, by the object it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TypeObject {
    /// A standalone user-defined type.
    Defined,
    Array {
        element: u32,
    },
    Row {
        relation: u32,
    },
}

impl CatalogObjects {
    /// The object `address` names; `None` for one that does not exist or is not a user object.
    pub(super) fn catalog_object(&self, address: ObjectAddress) -> Option<CatalogObject> {
        match address.class_id {
            uqa_sql::catalog::dependencies::EXTENSION_CLASS if address.sub_id == 0 => self
                .extensions
                .get(&address.object_id)
                .map(|_| CatalogObject::Extension(address.object_id)),
            uqa_sql::catalog::dependencies::STATISTIC_EXT_CLASS
                if address.sub_id == 0 && self.is_unpinned(address) =>
            {
                Some(CatalogObject::Statistics(address.object_id))
            }
            uqa_sql::catalog::dependencies::COLLATION_CLASS
                if address.sub_id == 0 && self.is_unpinned(address) =>
            {
                Some(CatalogObject::Collation(address.object_id))
            }
            uqa_sql::catalog::dependencies::LARGE_OBJECT_CLASS
                if address.sub_id == 0 && self.is_unpinned(address) =>
            {
                Some(CatalogObject::LargeObject(address.object_id))
            }
            USER_MAPPING_CLASS if address.sub_id == 0 => self
                .user_mappings
                .get(&address.object_id)
                .map(|&(key, object_id)| CatalogObject::UserMapping { key, object_id }),
            FOREIGN_WRAPPER_CLASS if address.sub_id == 0 => self
                .foreign_wrapper_object(address.object_id)
                .map(|(name, object_id)| CatalogObject::ForeignWrapper {
                    name: name.to_owned(),
                    object_id,
                }),
            FOREIGN_SERVER_CLASS if address.sub_id == 0 => self
                .foreign_server_object(address.object_id)
                .map(|(name, object_id)| CatalogObject::ForeignServer {
                    name: name.to_owned(),
                    object_id,
                }),
            RELATION_CLASS => {
                let relation = self.relation(address.object_id)?;
                if address.sub_id == 0 {
                    return Some(CatalogObject::Relation {
                        identity: relation.identity.clone(),
                        kind: relation.kind,
                        table: relation.table.clone(),
                    });
                }
                let column = relation
                    .columns
                    .iter()
                    .enumerate()
                    .find(|(index, column)| {
                        uqa_sql::catalog::relation_attributes::column_number(column, *index)
                            .is_ok_and(|number| i32::from(number) == address.sub_id)
                    })?
                    .1;
                Some(CatalogObject::Column {
                    relation: relation.identity.clone(),
                    kind: relation.kind,
                    name: column.name.clone(),
                })
            }
            TYPE_CLASS => Some(match self.type_object(address.object_id)? {
                TypeObject::Defined => CatalogObject::Type(address.object_id),
                TypeObject::Array { element } => CatalogObject::ArrayType { element },
                TypeObject::Row { relation } => CatalogObject::RowType { relation },
            }),
            PROCEDURE_CLASS => self
                .routine_object_id(address.object_id)
                .map(|object_id| CatalogObject::Routine { object_id }),
            uqa_sql::catalog::dependencies::TEXT_SEARCH_CONFIG_CLASS
            | uqa_sql::catalog::dependencies::TEXT_SEARCH_DICTIONARY_CLASS => self
                .text_search_definitions
                .object(address)
                .map(|_| CatalogObject::TextSearch(address)),
            uqa_sql::catalog::dependencies::TRANSFORM_CLASS => self
                .transforms
                .get(&address.object_id)
                .copied()
                .map(CatalogObject::Transform),
            uqa_sql::catalog::dependencies::DEFAULT_ACL_CLASS => self
                .default_acls
                .get(&address.object_id)
                .copied()
                .map(CatalogObject::DefaultACL),
            NAMESPACE_CLASS => self
                .namespace_name(address.object_id)
                .map(|name| CatalogObject::Schema(name.to_string())),
            class
                if uqa_sql::catalog::index::operator_families::declared::is_support_class(
                    class,
                ) =>
            {
                self.member_object(address)
            }
            uqa_sql::catalog::dependencies::OPERATOR_CLASS
            | uqa_sql::catalog::dependencies::CAST_CLASS
            | CONSTRAINT_CLASS
            | ATTRIBUTE_DEFAULT_CLASS
            | POLICY_CLASS
            | REWRITE_CLASS
            | TRIGGER_CLASS
            | uqa_sql::catalog::dependencies::PUBLICATION_CLASS
            | uqa_sql::catalog::dependencies::PUBLICATION_NAMESPACE_CLASS
            | uqa_sql::catalog::dependencies::PUBLICATION_RELATION_CLASS
            | uqa_sql::catalog::dependencies::EVENT_TRIGGER_CLASS => self.member_object(address),
            _ => None,
        }
    }

    fn member_object(&self, address: ObjectAddress) -> Option<CatalogObject> {
        let relation = |oid: &u32| {
            self.relation(*oid)
                .map(|relation| (relation.identity.clone(), relation.kind))
        };
        Some(match self.member(address.class_id, address.object_id)? {
            MemberObject::Constraint {
                name,
                owner: ConstraintOwner::Relation(owner),
                not_null,
            } => {
                let (relation, kind) = relation(owner)?;
                CatalogObject::RelationConstraint {
                    relation,
                    kind,
                    name: name.clone(),
                    not_null: *not_null,
                }
            }
            MemberObject::Constraint {
                name,
                owner: ConstraintOwner::Domain(domain),
                not_null,
            } => CatalogObject::DomainConstraint {
                domain: *domain,
                name: name.clone(),
                not_null: *not_null,
            },
            MemberObject::AttributeDefault {
                relation: owner,
                column,
            } => {
                let owner = self.relation(*owner)?;
                let definition = owner
                    .columns
                    .iter()
                    .enumerate()
                    .find(|(index, definition)| {
                        uqa_sql::catalog::relation_attributes::column_number(definition, *index)
                            .is_ok_and(|number| i32::from(number) == *column)
                    })?
                    .1;
                CatalogObject::ColumnDefault {
                    relation: owner.identity.clone(),
                    kind: owner.kind,
                    column: definition.name.clone(),
                }
            }
            MemberObject::Rule {
                name,
                relation: owner,
            } => {
                let (relation, kind) = relation(owner)?;
                CatalogObject::Rule {
                    relation,
                    kind,
                    name: name.clone(),
                }
            }
            MemberObject::Trigger {
                name,
                relation: owner,
            } => {
                let (relation, kind) = relation(owner)?;
                CatalogObject::Trigger {
                    relation,
                    kind,
                    name: name.clone(),
                }
            }
            MemberObject::Policy {
                relation: owner, ..
            } => CatalogObject::Policy {
                relation: self.relation(*owner)?.identity.clone(),
                oid: address.object_id,
            },
            MemberObject::Publication(_) => CatalogObject::Publication {
                oid: address.object_id,
                member: None,
            },
            MemberObject::PublicationMember { publication, .. } => CatalogObject::Publication {
                oid: *publication,
                member: Some(address),
            },
            MemberObject::EventTrigger(name) => CatalogObject::EventTrigger {
                name: name.clone(),
                oid: address.object_id,
            },
            MemberObject::IndexSupport => CatalogObject::IndexSupport(address),
            MemberObject::Operator => CatalogObject::Operator(address.object_id),
            MemberObject::Cast(key) => CatalogObject::Cast(*key),
            MemberObject::RangeCast { .. } => CatalogObject::RangeCast,
            MemberObject::Membership { .. } => return None,
        })
    }

    /// The address of a relation, or of one of its columns.
    pub(super) fn relation_address(
        &self,
        identity: &RelationIdentity,
        column: Option<&str>,
    ) -> Option<ObjectAddress> {
        let oid = self.relation_oid(identity)?;
        match column {
            None => Some(ObjectAddress::whole(RELATION_CLASS, oid)),
            Some(name) => Some(ObjectAddress::column(
                oid,
                self.relation(oid)?.column_number(name)?,
            )),
        }
    }

    /// The address of the constraint, trigger or rule named `name` on the relation.
    pub(super) fn relation_member_address(
        &self,
        class_id: u32,
        identity: &RelationIdentity,
        name: &str,
    ) -> Option<ObjectAddress> {
        let relation = self.relation_oid(identity)?;
        self.members_of_class(class_id)
            .find(|(_, member)| match member {
                MemberObject::Constraint {
                    name: member,
                    owner: ConstraintOwner::Relation(owner),
                    ..
                }
                | MemberObject::Rule {
                    name: member,
                    relation: owner,
                }
                | MemberObject::Trigger {
                    name: member,
                    relation: owner,
                }
                | MemberObject::Policy {
                    name: member,
                    relation: owner,
                } => *owner == relation && member == name,
                _ => false,
            })
            .map(|(oid, _)| ObjectAddress::whole(class_id, oid))
    }

    /// The address of the default of a relation's column.
    pub(super) fn column_default_address(
        &self,
        identity: &RelationIdentity,
        column: &str,
    ) -> Option<ObjectAddress> {
        let relation = self.relation_oid(identity)?;
        let number = self.relation(relation)?.column_number(column)?;
        self.members_of_class(ATTRIBUTE_DEFAULT_CLASS)
            .find(|(_, member)| {
                matches!(member, MemberObject::AttributeDefault { relation: owner, column }
                    if *owner == relation && *column == number)
            })
            .map(|(oid, _)| ObjectAddress::whole(ATTRIBUTE_DEFAULT_CLASS, oid))
    }

    /// The address of a domain's constraint.
    pub(super) fn domain_constraint_address(
        &self,
        domain: u32,
        name: &str,
    ) -> Option<ObjectAddress> {
        self.members_of_class(CONSTRAINT_CLASS)
            .find(|(_, member)| {
                matches!(member, MemberObject::Constraint { name: member, owner: ConstraintOwner::Domain(owner), .. }
                    if *owner == domain && member == name)
            })
            .map(|(oid, _)| ObjectAddress::whole(CONSTRAINT_CLASS, oid))
    }
}
