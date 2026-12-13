//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Logical replication commands keep remote publication names distinct from local objects.

use super::{CommandTag, PublicationChange, RoleSpecification};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, Copy, PartialEq, Eq)]
pub enum SubscriptionStream {
    Off,
    On,
    Parallel,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum SubscriptionSlot {
    None,
    Named(String),
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SubscriptionOptions {
    pub slot: Option<SubscriptionSlot>,
    pub binary: Option<bool>,
    pub streaming: Option<SubscriptionStream>,
    pub two_phase: Option<bool>,
    pub disable_on_error: Option<bool>,
    pub password_required: Option<bool>,
    pub run_as_owner: Option<bool>,
    pub failover: Option<bool>,
    pub synchronous_commit: Option<String>,
    pub origin: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub enum SubscriptionAction {
    Create {
        connection: String,
        publications: Vec<String>,
        connect: bool,
        enabled: bool,
        create_slot: bool,
        copy_data: bool,
        options: SubscriptionOptions,
    },
    /// ALTER checks the subscription, its owner and (for REFRESH) enabled
    /// state before reporting option errors found by the compiler.
    InvalidOptions {
        refresh: bool,
        error: Box<super::DeferredSQLError>,
    },
    Options(SubscriptionOptions),
    Connection(String),
    Publications {
        action: PublicationChange,
        publications: Vec<String>,
        refresh: bool,
        copy_data: bool,
    },
    Refresh {
        copy_data: bool,
    },
    Enabled(bool),
    Skip(u64),
    Rename(String),
    Owner(RoleSpecification),
    Drop {
        if_exists: bool,
        cascade: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubscriptionStmt {
    pub name: String,
    pub action: SubscriptionAction,
}

impl SubscriptionSlot {
    pub const NONE: &'static str = "none";
}

impl SubscriptionStmt {
    pub fn clone_with_control(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Self>, crate::SQLError> {
        crate::plan::copy::capture_stored_with_control(self, control)
    }

    pub(crate) const fn command_tag(&self) -> CommandTag {
        self.action.command_tag()
    }
}

impl std::fmt::Debug for SubscriptionAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // CREATE and ALTER can both carry connection credentials.
        f.debug_struct("SubscriptionAction")
            .field("command", &self.command_tag())
            .finish_non_exhaustive()
    }
}

impl SubscriptionAction {
    const fn command_tag(&self) -> CommandTag {
        match self {
            SubscriptionAction::Create { .. } => CommandTag::CreateSubscription,
            SubscriptionAction::Drop { .. } => CommandTag::DropSubscription,
            _ => CommandTag::AlterSubscription,
        }
    }
}
