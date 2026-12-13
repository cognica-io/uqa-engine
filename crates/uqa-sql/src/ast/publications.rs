//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL publication commands retain their parsed table references and row predicates.

use super::{CommandTag, Expr, RoleSpecification, TriggerEvent};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedActions {
    pub(crate) mask: u8,
}

impl PublishedActions {
    pub(crate) const EVENTS: &[TriggerEvent] = &[
        TriggerEvent::Insert,
        TriggerEvent::Update,
        TriggerEvent::Delete,
        TriggerEvent::Truncate,
    ];
    pub const ALL: Self = Self {
        mask: (1 << Self::EVENTS.len()) - 1,
    };
    pub fn contains(self, event: TriggerEvent) -> bool {
        self.mask & (1 << event as u8) != 0
    }
    pub(crate) fn enable(&mut self, event: TriggerEvent) {
        self.mask |= 1 << event as u8;
    }
    pub(crate) fn valid(self) -> bool {
        self.mask & !Self::ALL.mask == 0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicationOptions {
    pub actions: Option<PublishedActions>,
    pub via_root: Option<bool>,
    pub stored_generated: Option<bool>,
}

/// `PostgreSQL` checks the database privilege and publication identity before reporting an option error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PublicationParameters {
    Valid(PublicationOptions),
    Invalid(super::DeferredSQLError),
}

impl PublicationParameters {
    pub fn resolve(self) -> Result<PublicationOptions, crate::SQLError> {
        match self {
            Self::Valid(options) => Ok(options),
            Self::Invalid(error) => Err(error.into()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum PublicationMember {
    Table {
        relation: String,
        only: bool,
        columns: Vec<String>,
        filter: Option<Box<Expr>>,
    },
    Schema(Option<String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PublicationChange {
    Add,
    Drop,
    Set,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum PublicationStmt {
    Create {
        name: String,
        all_tables: bool,
        members: Vec<PublicationMember>,
        options: PublicationParameters,
    },
    Options {
        name: String,
        options: PublicationParameters,
    },
    Members {
        name: String,
        action: PublicationChange,
        members: Vec<PublicationMember>,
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

impl PublicationStmt {
    pub fn clone_with_control(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Self>, crate::SQLError> {
        crate::plan::copy::capture_stored_with_control(self, control)
    }

    pub(crate) const fn command_tag(&self) -> CommandTag {
        match self {
            Self::Create { .. } => CommandTag::CreatePublication,
            Self::Drop { .. } => CommandTag::DropPublication,
            _ => CommandTag::AlterPublication,
        }
    }
}
