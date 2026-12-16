//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The class, its family and each method member have independent catalog addresses.
//! A member owned by a class cannot be removed apart from that class.

mod record;
pub use crate::catalog::name::StoredName;

use super::{FamilyOperator, SupportProcedure};
use crate::{
    ast::{IndexMemberKind, IndexSupportKind},
    catalog::{
        access_methods::AccessMethodOID,
        dependencies::{ObjectAddress, OPCLASS_CLASS, OPFAMILY_CLASS},
        named_definitions::{sealed, CapturedDefinitions, DefinitionRegistry, StoredDefinition},
        VirtualRelation,
    },
    SQLError,
};
use std::num::NonZeroU32;
use uqa_core::{
    catalog_role::RoleIdentity,
    memory::{Produced, ProductionControl},
};

pub type IndexSupport = DefinitionRegistry<u32, StoredIndexSupport>;
pub type CapturedIndexSupport = CapturedDefinitions<u32, StoredIndexSupport>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NamedSupport {
    pub name: StoredName,
    pub namespace: NonZeroU32,
    pub owner: RoleIdentity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Class {
    pub declaration: NamedSupport,
    pub family: NonZeroU32,
    pub input: NonZeroU32,
    pub key: Option<NonZeroU32>,
    pub is_default: bool,
}

/// The input type pair describes a method slot. It can differ from the supporting procedure signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemberSlot {
    pub family: NonZeroU32,
    pub left: NonZeroU32,
    pub right: NonZeroU32,
    pub number: i16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberTarget {
    Operator {
        operator: NonZeroU32,
        sort_family: Option<NonZeroU32>,
    },
    Function(NonZeroU32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Member {
    pub slot: MemberSlot,
    pub target: MemberTarget,
    pub class: Option<NonZeroU32>,
}

impl Member {
    #[must_use]
    pub fn kind(self) -> IndexMemberKind {
        match self.target {
            MemberTarget::Operator { .. } => IndexMemberKind::Operator,
            MemberTarget::Function(_) => IndexMemberKind::Function,
        }
    }

    #[must_use]
    pub fn owner(self) -> ObjectAddress {
        self.class.map_or_else(
            || ObjectAddress::whole(OPFAMILY_CLASS, self.slot.family.get()),
            |class| ObjectAddress::whole(OPCLASS_CLASS, class.get()),
        )
    }

    #[must_use]
    pub fn operator(self, oid: u32, method: AccessMethodOID) -> Option<FamilyOperator> {
        let MemberTarget::Operator {
            operator,
            sort_family,
        } = self.target
        else {
            return None;
        };
        Some(FamilyOperator {
            oid,
            method: method.0,
            family: self.slot.family.get(),
            left_type: self.slot.left.get(),
            right_type: self.slot.right.get(),
            strategy: self.slot.number,
            operator: operator.get(),
            sort_family: sort_family.map_or(0, NonZeroU32::get),
        })
    }

    #[must_use]
    pub fn procedure(self, oid: u32) -> Option<SupportProcedure> {
        let MemberTarget::Function(function) = self.target else {
            return None;
        };
        Some(SupportProcedure {
            oid,
            family: self.slot.family.get(),
            left_type: self.slot.left.get(),
            right_type: self.slot.right.get(),
            number: self.slot.number,
            function: function.get(),
        })
    }
}

impl IndexSupportKind {
    #[must_use]
    pub const fn catalog_class(self) -> u32 {
        match self {
            Self::Class => OPCLASS_CLASS,
            Self::Family => OPFAMILY_CLASS,
        }
    }
}

impl IndexMemberKind {
    #[must_use]
    pub fn catalog_class(self) -> u32 {
        let relation = match self {
            Self::Operator => VirtualRelation::PgAmop,
            Self::Function => VirtualRelation::PgAmproc,
        };
        u32::try_from(relation.oid()).expect("method catalog OID")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupportObject {
    Family(NamedSupport),
    Class(Class),
    Member(Member),
}

impl SupportObject {
    #[must_use]
    pub fn declaration(&self) -> Option<(IndexSupportKind, &NamedSupport)> {
        match self {
            Self::Class(class) => Some((IndexSupportKind::Class, &class.declaration)),
            Self::Family(family) => Some((IndexSupportKind::Family, family)),
            Self::Member(_) => None,
        }
    }
    pub fn declaration_mut(&mut self) -> Option<(IndexSupportKind, &mut NamedSupport)> {
        match self {
            Self::Class(class) => Some((IndexSupportKind::Class, &mut class.declaration)),
            Self::Family(family) => Some((IndexSupportKind::Family, family)),
            Self::Member(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoredIndexSupport {
    pub oid: NonZeroU32,
    pub method: AccessMethodOID,
    pub object: SupportObject,
    pub temporary: bool,
}

impl StoredIndexSupport {
    #[must_use]
    pub fn address(self) -> ObjectAddress {
        let class = match self.object {
            SupportObject::Class(_) => OPCLASS_CLASS,
            SupportObject::Family(_) => OPFAMILY_CLASS,
            SupportObject::Member(member) => member.kind().catalog_class(),
        };
        ObjectAddress::whole(class, self.oid.get())
    }
}

impl sealed::Definition for StoredIndexSupport {}
impl StoredDefinition<u32> for StoredIndexSupport {
    fn is_temporary(&self, _: &u32) -> bool {
        self.temporary
    }
    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        control.check()?;
        Ok(control.finish(*self, control.empty_reservation())?)
    }
}

#[must_use]
pub fn is_support_class(class: u32) -> bool {
    matches!(class, OPCLASS_CLASS | OPFAMILY_CLASS)
        || class == IndexMemberKind::Operator.catalog_class()
        || class == IndexMemberKind::Function.catalog_class()
}
