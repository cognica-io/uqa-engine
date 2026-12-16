//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordered type options keep their source locations through role checks and lookup.

use super::DefinitionOption;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateBaseType {
    pub name: String,
    pub options: Vec<BaseTypeOption>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaseTypeOption {
    pub definition: DefinitionOption,
    pub position: Option<u32>,
}

/// The catalog boundary folds the spellings of a single attribute onto one key.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum BaseTypeAttribute {
    Like,
    InternalLength,
    Input,
    Output,
    Receive,
    Send,
    TypeModifierInput,
    TypeModifierOutput,
    Analyze,
    Subscript,
    Category,
    Preferred,
    Delimiter,
    Element,
    Default,
    PassedByValue,
    Alignment,
    Storage,
    Collatable,
}

impl BaseTypeAttribute {
    #[must_use]
    pub fn from_option(name: &str) -> Option<Self> {
        Some(match name {
            "like" => Self::Like,
            "internallength" => Self::InternalLength,
            "input" => Self::Input,
            "output" => Self::Output,
            "receive" => Self::Receive,
            "send" => Self::Send,
            "typmod_in" => Self::TypeModifierInput,
            "typmod_out" => Self::TypeModifierOutput,
            "analyze" | "analyse" => Self::Analyze,
            "subscript" => Self::Subscript,
            "category" => Self::Category,
            "preferred" => Self::Preferred,
            "delimiter" => Self::Delimiter,
            "element" => Self::Element,
            "default" => Self::Default,
            "passedbyvalue" => Self::PassedByValue,
            "alignment" => Self::Alignment,
            "storage" => Self::Storage,
            "collatable" => Self::Collatable,
            _ => return None,
        })
    }

    #[must_use]
    pub const fn names_object(self) -> bool {
        matches!(
            self,
            Self::Like
                | Self::Element
                | Self::Input
                | Self::Output
                | Self::Receive
                | Self::Send
                | Self::TypeModifierInput
                | Self::TypeModifierOutput
                | Self::Analyze
                | Self::Subscript
        )
    }
}
