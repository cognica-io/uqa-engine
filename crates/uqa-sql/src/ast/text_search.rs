//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Text search DDL keeps names unbound until the statement acquires its catalog transaction.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextSearchConfigurationOption {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextSearchConfigurationStmt {
    Create {
        name: Vec<String>,
        options: Vec<TextSearchConfigurationOption>,
    },
    Map {
        name: Vec<String>,
        tokens: Vec<String>,
        change: TextSearchMappingChange,
    },
    Drop {
        names: Vec<Vec<String>>,
        if_exists: bool,
        cascade: bool,
    },
}

impl TextSearchConfigurationStmt {
    pub const fn command_tag(&self) -> &'static str {
        match self {
            Self::Create { .. } => "CREATE TEXT SEARCH CONFIGURATION",
            Self::Map { .. } => "ALTER TEXT SEARCH CONFIGURATION",
            Self::Drop { .. } => "DROP TEXT SEARCH CONFIGURATION",
        }
    }
}
