//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Collation DDL retains unbound identifiers until the statement's catalog transaction.

use super::{DefinitionOption, RoleSpecification};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CollationOption {
    From(Vec<String>),
    Attribute(DefinitionOption),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlterCollationAction {
    RenameTo(String),
    SetSchema(String),
    OwnerTo(RoleSpecification),
    RefreshVersion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CollationStmt {
    Create {
        name: Vec<String>,
        options: Vec<CollationOption>,
        if_not_exists: bool,
    },
    Alter {
        name: Vec<String>,
        action: AlterCollationAction,
    },
    Drop {
        names: Vec<Vec<String>>,
        if_exists: bool,
        cascade: bool,
    },
}

impl CollationStmt {
    pub const fn command_tag(&self) -> &'static str {
        self.resolved_tag().name()
    }

    pub(crate) const fn resolved_tag(&self) -> super::CommandTag {
        match self {
            Self::Create { .. } => super::CommandTag::CreateCollation,
            Self::Alter { .. } => super::CommandTag::AlterCollation,
            Self::Drop { .. } => super::CommandTag::DropCollation,
        }
    }
}
