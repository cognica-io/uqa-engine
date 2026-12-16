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

    pub const fn label(self) -> &'static str {
        match self {
            Self::Overlap => Collection::Overlap.label(),
            Self::Contains => Collection::Contains.label(),
            Self::ContainedBy => Collection::ContainedBy.label(),
            Self::Match => "fts_match",
            Self::PathExists => "jsonpath_exists",
            Self::Adjacent => "range_adjacent",
            Self::DeletePath => "json_delete_path",
            Self::HasKey => "json_has_key",
            Self::HasAnyKey => "json_has_any_key",
            Self::HasAllKeys => "json_has_all_keys",
        }
    }
}
