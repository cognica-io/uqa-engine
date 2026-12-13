//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Durable subscriber configuration. Publications belong to the remote
//! database. The local catalog owns their order and the subscription identity.

mod attributes;
mod connection;
mod relations;
pub mod reports;

pub use attributes::SubscriptionAttribute;
pub use relations::{SubscriptionRelation, SubscriptionRelationState, TableSyncProgress};

pub const SUBSCRIPTION_NAME_INDEX: &str = "pg_subscription_subname_index";

use super::{
    name::valid_stored_identifier,
    named_definitions::{CapturedDefinitions, DefinitionRegistry},
    replication_origins::ReplicationOriginID,
    roles::RoleIdentity,
};
use crate::{
    ast::{SubscriptionOptions, SubscriptionSlot, SubscriptionStream},
    semantics::parameters::{
        catalog::{SUBSCRIPTION_COMMIT_DEFAULT, SYNCHRONOUS_COMMIT},
        value::parse_setting,
    },
    SQLError,
};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use uqa_core::memory::{ProductionControl, ProductionMap};

pub type Subscriptions = DefinitionRegistry<String, StoredSubscription>;
pub type CapturedSubscriptions = CapturedDefinitions<String, StoredSubscription>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubscriptionTwoPhase {
    Disabled,
    Pending,
    Enabled,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Each flag is an independent Boolean attribute of pg_subscription"
)]
pub struct StoredSubscription {
    pub oid: NonZeroU32,
    pub owner: RoleIdentity,
    pub skip_lsn: u64,
    pub enabled: bool,
    pub binary: bool,
    pub streaming: SubscriptionStream,
    pub two_phase: SubscriptionTwoPhase,
    pub disable_on_error: bool,
    pub password_required: bool,
    pub run_as_owner: bool,
    pub failover: bool,
    pub connection: String,
    pub slot_name: Option<String>,
    pub synchronous_commit: String,
    pub publications: Vec<String>,
    pub origin: String,
    pub relations: Vec<SubscriptionRelation>,
}

impl std::fmt::Debug for StoredSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Keep connection credentials out of registry and publisher diagnostics.
        f.debug_struct("StoredSubscription")
            .field("oid", &self.oid)
            .field("owner", &self.owner)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

macro_rules! catalog_codes {
    ($ty:ty, $($variant:ident => $code:literal),+ $(,)?) => {
        impl $ty {
            pub const fn catalog_code(self) -> u8 {
                match self { $(Self::$variant => $code,)+ }
            }
            pub(crate) const fn from_catalog_code(code: u8) -> Option<Self> {
                match code { $($code => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

catalog_codes!(SubscriptionRelationState, Initialize => b'i', Copying => b'd', FinishedCopy => b'f', Synchronized => b's', Ready => b'r');
catalog_codes!(SubscriptionStream, Off => b'f', On => b't', Parallel => b'p');
catalog_codes!(SubscriptionTwoPhase, Disabled => b'd', Pending => b'p', Enabled => b'e');

impl StoredSubscription {
    pub fn new(
        oid: NonZeroU32,
        owner: RoleIdentity,
        name: &str,
        connection: String,
        publications: Vec<String>,
        enabled: bool,
        options: &SubscriptionOptions,
    ) -> Self {
        let mut row = Self {
            oid,
            owner,
            skip_lsn: 0,
            enabled,
            binary: false,
            streaming: SubscriptionStream::Parallel,
            two_phase: SubscriptionTwoPhase::Disabled,
            disable_on_error: false,
            password_required: true,
            run_as_owner: false,
            failover: false,
            connection,
            slot_name: Some(name.to_owned()),
            synchronous_commit: SUBSCRIPTION_COMMIT_DEFAULT.to_owned(),
            publications,
            origin: ReplicationOriginID::ANY.to_owned(),
            relations: Vec::new(),
        };
        row.apply(options);
        row
    }

    pub fn apply(&mut self, options: &SubscriptionOptions) {
        if let Some(slot) = &options.slot {
            self.slot_name = match slot {
                SubscriptionSlot::None => None,
                SubscriptionSlot::Named(name) => Some(name.clone()),
            };
        }
        if let Some(enabled) = options.two_phase {
            self.two_phase = match (enabled, self.two_phase) {
                (false, _) => SubscriptionTwoPhase::Disabled,
                (true, SubscriptionTwoPhase::Disabled) => SubscriptionTwoPhase::Pending,
                (true, previous) => previous,
            };
        }
        self.binary = options.binary.unwrap_or(self.binary);
        self.streaming = options.streaming.unwrap_or(self.streaming);
        self.disable_on_error = options.disable_on_error.unwrap_or(self.disable_on_error);
        self.password_required = options.password_required.unwrap_or(self.password_required);
        self.run_as_owner = options.run_as_owner.unwrap_or(self.run_as_owner);
        self.failover = options.failover.unwrap_or(self.failover);
        if let Some(value) = &options.synchronous_commit {
            self.synchronous_commit.clone_from(value);
        }
        if let Some(value) = &options.origin {
            self.origin.clone_from(value);
        }
    }

    pub fn valid_definition(&self) -> bool {
        (!self.enabled || self.slot_name.is_some())
            && self
                .slot_name
                .as_deref()
                .is_none_or(valid_stored_identifier)
            && !self.connection.contains('\0')
            && ReplicationOriginID::valid_filter(&self.origin)
            && parse_setting(&SYNCHRONOUS_COMMIT, &self.synchronous_commit).is_ok()
            && !self.publications.is_empty()
            && self
                .publications
                .iter()
                .all(|name| valid_stored_identifier(name))
    }

    pub(crate) fn validate_record(&self, control: &ProductionControl<'_>) -> Result<(), SQLError> {
        if !self.valid_definition() {
            return Err(crate::ast::stored_input::invalid().into());
        }
        self.validate_relations(control)?;
        self.validate_connection(false, control)?;
        Self::validate_publications(&self.publications, control)
    }

    pub fn validate_publications(
        names: &[String],
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let mut seen = ProductionMap::new(*control);
        for name in names {
            if seen.insert_copy(name.as_str(), ())?.is_some() {
                return Err(SQLError::Routine {
                    sqlstate: "42710".into(),
                    message: format!("publication name \"{name}\" used more than once"),
                });
            }
        }
        Ok(())
    }

    pub fn origin_name(&self) -> String {
        ReplicationOriginID::subscription_name(self.oid)
    }
}
