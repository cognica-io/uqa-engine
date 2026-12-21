//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Diagnostics for objects attached to a relation.

use crate::{error::RequestedRelationName, SQLError, SQLNotice};
use uqa_core::RelationIdentity;

/// Errors describe the selected catalog entry. DROP IF EXISTS notices describe
/// the reference in the command, including only the schema supplied there.
#[derive(Clone, Copy)]
pub struct AttachmentTarget<'a> {
    pub relation: &'a RelationIdentity,
    pub requested: &'a str,
}

#[derive(Clone, Copy)]
pub enum AttachedObject {
    Trigger,
    Rule,
    Policy,
}

impl AttachedObject {
    fn kind(self) -> &'static str {
        match self {
            Self::Trigger => "trigger",
            Self::Rule => "rule",
            Self::Policy => "policy",
        }
    }

    pub fn duplicate(self, name: &str, relation: &RelationIdentity) -> SQLError {
        let owner = match self {
            Self::Trigger | Self::Rule => "relation",
            Self::Policy => "table",
        };
        SQLError::Routine {
            sqlstate: "42710".into(),
            message: format!(
                "{} \"{name}\" for {owner} \"{}\" already exists",
                self.kind(),
                relation.name
            ),
        }
    }

    pub fn undefined(self, name: &str, relation: &RelationIdentity) -> SQLError {
        let owner = match self {
            Self::Trigger | Self::Policy => "table",
            Self::Rule => "relation",
        };
        SQLError::Routine {
            sqlstate: "42704".into(),
            message: format!(
                "{} \"{name}\" for {owner} \"{}\" does not exist",
                self.kind(),
                relation.name
            ),
        }
    }

    pub fn missing_drop(
        self,
        target: AttachmentTarget<'_>,
        name: &str,
        if_exists: bool,
        notice: impl FnOnce(SQLNotice),
    ) -> Result<(), SQLError> {
        if !if_exists {
            return Err(self.undefined(name, target.relation));
        }
        notice(SQLNotice::notice(format!(
            "{} \"{name}\" for relation \"{}\" does not exist, skipping",
            self.kind(),
            RequestedRelationName(target.requested)
        )));
        Ok(())
    }
}
