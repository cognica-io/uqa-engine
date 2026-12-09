//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Text search DDL keeps names unbound until the statement acquires its catalog transaction.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextSearchOption {
    pub name: String,
    pub value: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextSearchMappingChange {
    Add(Vec<Vec<String>>),
    Set(Vec<Vec<String>>),
    Replace { old: Vec<String>, new: Vec<String> },
    Drop { if_exists: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextSearchObjectKind {
    Configuration,
    Dictionary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextSearchStmt {
    Create {
        name: Vec<String>,
        options: Vec<TextSearchOption>,
    },
    Map {
        name: Vec<String>,
        tokens: Vec<String>,
        change: TextSearchMappingChange,
    },
    Drop {
        kind: TextSearchObjectKind,
        names: Vec<Vec<String>>,
        if_exists: bool,
        cascade: bool,
    },
}

impl TextSearchStmt {
    pub const fn command_tag(&self) -> &'static str {
        self.resolved_tag().name()
    }

    pub(crate) const fn resolved_tag(&self) -> super::CommandTag {
        match self {
            Self::Create { .. } => super::CommandTag::CreateTextSearchConfiguration,
            Self::Map { .. } => super::CommandTag::AlterTextSearchConfiguration,
            Self::Drop { kind, .. } => match kind {
                TextSearchObjectKind::Configuration => {
                    super::CommandTag::DropTextSearchConfiguration
                }
                TextSearchObjectKind::Dictionary => super::CommandTag::DropTextSearchDictionary,
            },
        }
    }
}
