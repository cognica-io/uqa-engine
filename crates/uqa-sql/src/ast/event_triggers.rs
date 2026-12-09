//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database event trigger declarations. The catalog checks event and filter names after the creator's privileges.

use super::{CommandTag, EventEnableMode, RoleSpecification};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventTriggerFilter {
    pub variable: String,
    pub values: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventTriggerStmt {
    Create {
        name: String,
        event: String,
        filters: Vec<EventTriggerFilter>,
        function: String,
    },
    SetEnabled {
        name: String,
        mode: EventEnableMode,
    },
    Rename {
        name: String,
        new_name: String,
    },
    Owner {
        name: String,
        owner: RoleSpecification,
    },
    Drop {
        names: Vec<String>,
        if_exists: bool,
        cascade: bool,
    },
}

impl EventTriggerStmt {
    pub(crate) const fn command_tag(&self) -> CommandTag {
        match self {
            Self::Create { .. } => CommandTag::CreateEventTrigger,
            Self::SetEnabled { .. } | Self::Rename { .. } | Self::Owner { .. } => {
                CommandTag::AlterEventTrigger
            }
            Self::Drop { .. } => CommandTag::DropEventTrigger,
        }
    }
}
