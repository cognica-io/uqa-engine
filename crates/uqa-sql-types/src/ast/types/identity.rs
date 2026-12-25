//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! OID identities of user-defined types. Stored syntax, routine signatures and bound casts name a user-defined type by identity, so a rename, a schema move or a different search path cannot change which type they mean; output spells the type's current name. `#` cannot occur in an unquoted type name, and quoted names keep their quotes, so an identity never collides with a name as written.

use super::ColumnType;
mod input;
mod production;
pub use input::TypeIdentityInputError;

const BASE_PREFIX: &str = "base#";
const SHELL_PREFIX: &str = "shell#";
const ENUM_PREFIX: &str = "enum#";
const DOMAIN_PREFIX: &str = "domain#";
const COMPOSITE_PREFIX: &str = "composite#";
const RANGE_PREFIX: &str = "range#";
const MULTIRANGE_PREFIX: &str = "multirange#";

pub(super) fn write_identity(ty: &ColumnType, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    let identity = UserTypeIdentity::scalar(ty)
        .expect("catalog identity formatter requires a user-defined scalar type");
    write!(f, "{}{}", identity.kind.prefix(), identity.oid)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserTypeKind {
    /// A forward declaration used by a type support function before completion.
    Shell,
    Base,
    Enum,
    Domain,
    Composite,
    Range,
    Multirange,
}

impl UserTypeKind {
    const fn prefix(self) -> &'static str {
        match self {
            Self::Shell => SHELL_PREFIX,
            Self::Base => BASE_PREFIX,
            Self::Enum => ENUM_PREFIX,
            Self::Domain => DOMAIN_PREFIX,
            Self::Composite => COMPOSITE_PREFIX,
            Self::Range => RANGE_PREFIX,
            Self::Multirange => MULTIRANGE_PREFIX,
        }
    }
}

/// A parsed identity: the type's kind and OID, and the number of array dimensions around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserTypeIdentity {
    pub kind: UserTypeKind,
    pub oid: u32,
    pub dimensions: usize,
}

impl UserTypeIdentity {
    /// Identify a catalog scalar without rendering or reparsing its routine signature.
    #[must_use]
    pub const fn scalar(ty: &ColumnType) -> Option<Self> {
        let (kind, oid) = match ty {
            ColumnType::Shell(reference) => (UserTypeKind::Shell, reference.oid),
            ColumnType::Base(reference) => (UserTypeKind::Base, reference.oid),
            ColumnType::Enum(reference) => (UserTypeKind::Enum, reference.oid),
            ColumnType::Composite(reference) => (UserTypeKind::Composite, reference.oid),
            ColumnType::Domain { oid, .. } => (UserTypeKind::Domain, *oid),
            ColumnType::DeclaredRange(reference) => (UserTypeKind::Range, reference.oid),
            ColumnType::DeclaredMultirange(reference) => (UserTypeKind::Multirange, reference.oid),
            _ => return None,
        };
        Some(Self {
            kind,
            oid,
            dimensions: 0,
        })
    }

    /// A routine signature references a scalar catalog object before it owns any array.
    #[must_use]
    pub fn scalar_name(kind: UserTypeKind, oid: u32) -> String {
        format!("{}{oid}", kind.prefix())
    }

    /// Parse `enum#<oid>`, `domain#<oid>` or `composite#<oid>` with any number of `[]` suffixes.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        crate::catalog::work::inline(input::parse(
            name,
            &uqa_core::memory::ProductionControl::uncontrolled(),
            &mut (),
        ))
        .expect("ordinary type identity parsing cannot be cancelled or limited")
    }
}

impl ColumnType {
    /// Whether a retained value of this type may name database-owned catalog identities. Anonymous records and polymorphic arrays may contain user-defined fields or elements, so their original database remains required even without a declared outer OID.
    #[must_use]
    pub fn is_catalog_dependent(&self) -> bool {
        let mut ty = self;
        while let Self::Array(element) = ty {
            ty = element;
        }
        matches!(
            ty,
            Self::Named(_)
                | Self::Shell(_)
                | Self::Base(_)
                | Self::Enum(_)
                | Self::Composite(_)
                | Self::Domain { .. }
                | Self::DeclaredRange(_)
                | Self::DeclaredMultirange(_)
                | Self::Record
                | Self::AnyArray
        )
    }

    /// The identity of a user-defined type or an array of one; built-in types have none.
    #[must_use]
    pub fn user_type_identity(&self) -> Option<String> {
        self.user_type_identity_with_control(&uqa_core::memory::ProductionControl::uncontrolled())
            .expect("ordinary catalog identity cannot be cancelled or limited")
            .map(|value| {
                value
                    .into_uncontrolled()
                    .expect("ordinary catalog identity")
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{UserTypeIdentity, UserTypeKind};
    use crate::ast::{ColumnType, EnumTypeReference};

    #[test]
    fn identities_round_trip_through_arrays() {
        let mood = ColumnType::Enum(EnumTypeReference {
            schema: "public".into(),
            name: "mood".into(),
            oid: 20_000,
            array_oid: 20_001,
        });
        let array = ColumnType::Array(Box::new(ColumnType::Array(Box::new(mood))));
        assert!(array.is_catalog_dependent());
        assert!(ColumnType::Record.is_catalog_dependent());
        assert!(!ColumnType::Array(Box::new(ColumnType::Integer)).is_catalog_dependent());
        let identity = array.user_type_identity().unwrap();
        assert_eq!(identity, "enum#20000[][]");
        assert_eq!(
            UserTypeIdentity::parse(&identity),
            Some(UserTypeIdentity {
                kind: UserTypeKind::Enum,
                oid: 20_000,
                dimensions: 2,
            })
        );
        assert_eq!(
            UserTypeIdentity::parse("composite#9[]"),
            Some(UserTypeIdentity {
                kind: UserTypeKind::Composite,
                oid: 9,
                dimensions: 1,
            })
        );
        assert_eq!(
            UserTypeIdentity::parse("domain#7"),
            Some(UserTypeIdentity {
                kind: UserTypeKind::Domain,
                oid: 7,
                dimensions: 0,
            })
        );
        for name in ["\"enum#1\"", "enum#", "enum#x", "domain#-1", "integer"] {
            assert_eq!(UserTypeIdentity::parse(name), None, "{name}");
        }
        assert_eq!(ColumnType::Integer.user_type_identity(), None);
    }
}
