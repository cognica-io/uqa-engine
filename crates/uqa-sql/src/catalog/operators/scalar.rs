//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Binary operator syntax whose bootstrap implementation is a scalar call.
//! Keeping its operation in the tree distinguishes a call to a function
//! with the same label from a candidate for operator overload resolution.

use super::CollectionOperator as Collection;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[repr(u8)]
pub enum ScalarOperator {
    Overlap,
    Contains,
    ContainedBy,
    Match,
    PathExists,
    Adjacent,
    DeletePath,
    HasKey,
    HasAnyKey,
    HasAllKeys,
}

impl ScalarOperator {
    // The discriminant is the compact catalog image tag.
    const ALL: [Self; 10] = [
        Self::Overlap,
        Self::Contains,
        Self::ContainedBy,
        Self::Match,
        Self::PathExists,
        Self::Adjacent,
        Self::DeletePath,
        Self::HasKey,
        Self::HasAnyKey,
        Self::HasAllKeys,
    ];

    pub(crate) fn from_tag(tag: u8) -> Option<Self> {
        Self::ALL
            .get(usize::from(tag))
            .copied()
            .filter(|op| *op as u8 == tag)
    }

    pub(crate) fn from_symbol(symbol: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|op| op.symbol() == symbol)
    }

    pub(crate) const fn collection(self) -> Option<Collection> {
        match self {
            Self::Contains => Some(Collection::Contains),
            Self::ContainedBy => Some(Collection::ContainedBy),
            Self::Overlap => Some(Collection::Overlap),
            _ => None,
        }
    }

    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Overlap => Collection::Overlap.symbol(),
            Self::Contains => Collection::Contains.symbol(),
            Self::ContainedBy => Collection::ContainedBy.symbol(),
            Self::Match => "@@",
            Self::PathExists => "@?",
            Self::Adjacent => "-|-",
            Self::DeletePath => "#-",
            Self::HasKey => "?",
            Self::HasAnyKey => "?|",
            Self::HasAllKeys => "?&",
        }
    }

    const EXISTENCE: [Self; 3] = [Self::HasKey, Self::HasAnyKey, Self::HasAllKeys];

    pub(crate) fn uses_json_existence_kernel(self) -> bool {
        Self::EXISTENCE.contains(&self)
    }

    pub(crate) fn uses_catalog_procedure(self) -> bool {
        self.uses_json_existence_kernel() || self == Self::PathExists
    }

    pub(crate) fn json_existence_function(name: &str) -> Option<Self> {
        crate::catalog::builtin_routines::lookup_catalog_name(name, |local| {
            Self::EXISTENCE.into_iter().find(|op| op.label() == local)
        })
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Overlap => Collection::Overlap.label(),
            Self::Contains => Collection::Contains.label(),
            Self::ContainedBy => Collection::ContainedBy.label(),
            Self::Match => "fts_match",
            Self::PathExists => "jsonpath_exists",
            Self::Adjacent => "range_adjacent",
            Self::DeletePath => "json_delete_path",
            Self::HasKey => crate::catalog::builtin_routines::JSONB_EXISTS.name,
            Self::HasAnyKey => crate::catalog::builtin_routines::JSONB_EXISTS_ANY.name,
            Self::HasAllKeys => crate::catalog::builtin_routines::JSONB_EXISTS_ALL.name,
        }
    }
}
