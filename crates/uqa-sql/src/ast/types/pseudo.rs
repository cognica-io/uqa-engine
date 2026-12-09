//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use serde::{Deserialize, Serialize};

/// Built-in expression types without a stored-column representation. `ColumnType::AnyArray` retains its original persisted identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u32)]
pub enum ExpressionPseudoType {
    Unknown = 705,
    CString = 2275,
    Any = 2276,
    AnyElement = 2283,
    AnyNonArray = 2776,
    AnyEnum = 3500,
    AnyRange = 3831,
    AnyMultiRange = 4537,
    AnyCompatibleMultiRange = 4538,
    AnyCompatible = 5077,
    AnyCompatibleArray = 5078,
    AnyCompatibleNonArray = 5079,
    AnyCompatibleRange = 5080,
    Trigger = 2279,
    EventTrigger = 3838,
}

impl ExpressionPseudoType {
    pub const ALL: [Self; 15] = [
        Self::Unknown,
        Self::CString,
        Self::Any,
        Self::AnyElement,
        Self::AnyNonArray,
        Self::AnyEnum,
        Self::AnyRange,
        Self::AnyMultiRange,
        Self::AnyCompatibleMultiRange,
        Self::AnyCompatible,
        Self::AnyCompatibleArray,
        Self::AnyCompatibleNonArray,
        Self::AnyCompatibleRange,
        Self::Trigger,
        Self::EventTrigger,
    ];

    pub fn from_oid(oid: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|ty| *ty as u32 == oid)
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|ty| ty.name() == name)
    }

    /// Match a decoded catalog identifier, including a quoted reference borrowed from a declaration.
    pub(crate) fn from_identifier(name: uqa_core::RelationName<'_>) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|ty| uqa_core::RelationName::decoded(ty.name()) == name)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::CString => "cstring",
            Self::Any => "any",
            Self::AnyElement => "anyelement",
            Self::AnyNonArray => "anynonarray",
            Self::AnyEnum => "anyenum",
            Self::AnyRange => "anyrange",
            Self::AnyMultiRange => "anymultirange",
            Self::AnyCompatibleMultiRange => "anycompatiblemultirange",
            Self::AnyCompatible => "anycompatible",
            Self::AnyCompatibleArray => "anycompatiblearray",
            Self::AnyCompatibleNonArray => "anycompatiblenonarray",
            Self::AnyCompatibleRange => "anycompatiblerange",
            Self::Trigger => "trigger",
            Self::EventTrigger => "event_trigger",
        }
    }

    pub const fn is_trigger_handler(self) -> bool {
        matches!(self, Self::Trigger | Self::EventTrigger)
    }
}

impl super::ColumnType {
    pub(crate) fn expression_pseudo_type_by_name(name: &str) -> Option<Self> {
        match name {
            "anyarray" => Some(Self::AnyArray),
            name => ExpressionPseudoType::from_name(name).map(Self::Pseudo),
        }
    }

    /// A fixed routine coerces concrete parameters to their declaration. Pseudo-type parameters retain their actual operand type.
    pub(crate) const fn fixed_parameter_cast_target(&self) -> Option<&Self> {
        match self {
            Self::AnyArray | Self::Pseudo(_) => None,
            ty => Some(ty),
        }
    }
}
