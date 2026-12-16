//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Extension commands keep the parser's object kind and quoted spelling.

use super::{CatalogObjectTarget, CommandTag};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ExtensionStmt {
    Create {
        name: String,
        if_not_exists: bool,
        schema: Option<String>,
        version: Option<String>,
        cascade: bool,
    },
    Update {
        name: String,
        version: Option<String>,
    },
    SetSchema {
        name: String,
        schema: String,
    },
    Member {
        name: String,
        add: bool,
        target: CatalogObjectTarget,
    },
    Drop {
        names: Vec<String>,
        if_exists: bool,
        cascade: bool,
    },
}

impl ExtensionStmt {
    pub(crate) const fn command_tag(&self) -> CommandTag {
        match self {
            Self::Create { .. } => CommandTag::CreateExtension,
            Self::Drop { .. } => CommandTag::DropExtension,
            _ => CommandTag::AlterExtension,
        }
    }
}
