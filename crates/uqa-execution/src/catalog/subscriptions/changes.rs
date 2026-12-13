//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Validate changes against the locked tuple. Only actions that read or
//! change a remote publication or slot consult the host's publisher.

use super::{error, outside_block, SubscriptionContext, SubscriptionRegistry};
use crate::catalog::replication_origins::progress::Command;
use uqa_core::{memory::ProductionControl, LogSequenceNumber, Value};
use uqa_sql::{
    ast::{
        PublicationChange, RoleAttribute, SubscriptionAction as Action, SubscriptionOptions,
        SubscriptionSlot,
    },
    catalog::{
        roles::identity::RoleSubject,
        subscriptions::{StoredSubscription, SubscriptionTwoPhase},
    },
    SQLError,
};

/// A publisher request after local authorization and option checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublisherOperation {
    Create {
        create_slot: bool,
        copy_data: bool,
    },
    Refresh {
        copy_data: bool,
    },
    AlterSlot {
        disable_two_phase: bool,
        failover: Option<bool>,
    },
    Drop,
}

/// A transport supplies the remote half of a subscription command. The
/// connection string is sensitive and must not appear in logs or diagnostics.
pub trait SubscriptionPublisher: Send + Sync {
    fn apply(
        &self,
        subscription: &StoredSubscription,
        operation: PublisherOperation,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError>;
}

fn prerequisite(message: impl Into<String>) -> SQLError {
    error("55000", message)
}

fn change_publications(
    name: &str,
    row: &mut StoredSubscription,
    action: PublicationChange,
    names: Vec<String>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    StoredSubscription::validate_publications(&names, control)?;
    match action {
        PublicationChange::Set => row.publications = names,
        PublicationChange::Add | PublicationChange::Drop => {
            for publication in names {
                control.check()?;
                let position = row
                    .publications
                    .iter()
                    .position(|existing| *existing == publication);
                match (action, position) {
                    (PublicationChange::Add, None) => row.publications.push(publication),
                    (PublicationChange::Drop, Some(i)) => {
                        row.publications.remove(i);
                    }
                    (PublicationChange::Add, Some(_)) => {
                        return Err(error(
                            "42710",
                            format!(
                            "publication \"{publication}\" is already in subscription \"{name}\""
                        ),
                        ))
                    }
                    (PublicationChange::Drop, None) => {
                        return Err(error(
                            "42P17",
                            format!(
                                "publication \"{publication}\" is not in subscription \"{name}\""
                            ),
                        ))
                    }
                    (PublicationChange::Set, _) => unreachable!(),
                }
            }
            if row.publications.is_empty() {
                return Err(error(
                    "42P17",
                    "cannot drop all the publications from a subscription",
                ));
            }
        }
    }
    Ok(())
}

fn refresh(
    row: &StoredSubscription,
    action: Option<PublicationChange>,
    copy_data: Result<bool, SQLError>,
    in_block: bool,
) -> Result<PublisherOperation, SQLError> {
    let command = match action {
        None => "ALTER SUBSCRIPTION ... REFRESH",
        Some(_) => "ALTER SUBSCRIPTION with refresh",
    };
    let operation = action.map(|kind| match kind {
        PublicationChange::Set => "ALTER SUBSCRIPTION ... SET PUBLICATION",
        PublicationChange::Add => "ALTER SUBSCRIPTION ... ADD PUBLICATION",
        PublicationChange::Drop => "ALTER SUBSCRIPTION ... DROP PUBLICATION",
    });
    if !row.enabled {
        let hint = operation.map(|sql| {
            let suffix = if action == Some(PublicationChange::Set) {
                ""
            } else {
                " instead"
            };
            format!("Use {sql} ... WITH (refresh = false){suffix}.")
        });
        return Err(SQLError::Diagnostic {
            sqlstate: "55000".into(),
            message: format!("{command} is not allowed for disabled subscriptions"),
            detail: None,
            hint,
        });
    }
    let copy_data = copy_data?;
    if copy_data && row.two_phase == SubscriptionTwoPhase::Enabled {
        let (suffix, hint) = match operation {
            None => (
                " with copy_data",
                format!("Use {command} with copy_data = false, or use DROP/CREATE SUBSCRIPTION."),
            ),
            Some(sql) => (
                " and copy_data",
                format!(
                    "Use {sql} with refresh = false, or with copy_data = false, or use DROP/CREATE SUBSCRIPTION."
                ),
            ),
        };
        return Err(SQLError::Diagnostic {
            sqlstate: "55000".into(),
            message: format!("{command}{suffix} is not allowed when two_phase is enabled"),
            detail: None,
            hint: Some(hint),
        });
    }
    outside_block(command, in_block)?;
    Ok(PublisherOperation::Refresh { copy_data })
}

impl<R: SubscriptionRegistry> SubscriptionContext<'_, R> {
    pub(super) fn publisher(
        &self,
        row: &StoredSubscription,
        operation: PublisherOperation,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let publisher = self.publisher.as_ref().ok_or_else(|| {
            error(
                "08006",
                "could not connect to the publisher: no subscription publisher is configured",
            )
        })?;
        control.check()?;
        publisher.apply(row, operation, control)
    }

    pub(super) fn require_password_privilege(&self, required: bool) -> Result<(), SQLError> {
        if !required && !self.authority.current_user_is_superuser() {
            return Err(SQLError::Diagnostic {
                sqlstate: "42501".into(),
                message: "password_required=false is superuser-only".into(),
                detail: None,
                hint: Some(
                    "Subscriptions with the password_required option set to false may only be created or modified by the superuser.".into(),
                ),
            });
        }
        Ok(())
    }

    pub(super) fn check_connection(
        &self,
        row: &StoredSubscription,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let roles = self.roles.roles.role_definitions();
        let owner = row
            .owner
            .role_definition_with_control(&roles, control)?
            .ok_or_else(|| SQLError::Internal("subscription owner is missing".into()))?;
        row.validate_connection(!owner.has(RoleAttribute::Superuser), control)
    }

    fn set_options(
        &self,
        row: &mut StoredSubscription,
        options: &SubscriptionOptions,
        in_block: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        if row.enabled && matches!(options.slot, Some(SubscriptionSlot::None)) {
            return Err(prerequisite(
                "cannot set slot_name = NONE for enabled subscription",
            ));
        }
        self.require_password_privilege(
            options.password_required.unwrap_or(row.password_required),
        )?;
        let disable_two_phase = options.two_phase == Some(false);
        for (option, remote) in [
            ("two_phase", options.two_phase.map(|enable| !enable)),
            ("failover", options.failover.map(|_| true)),
        ] {
            let Some(remote) = remote else { continue };
            if row.enabled {
                return Err(prerequisite(format!(
                    "cannot set option \"{option}\" for enabled subscription"
                )));
            }
            if remote {
                if row.slot_name.is_none() {
                    return Err(prerequisite(format!(
                        "cannot set option \"{option}\" for a subscription that does not have a slot name"
                    )));
                }
                outside_block(&format!("ALTER SUBSCRIPTION ... SET ({option})"), in_block)?;
                if options.slot.is_some() && disable_two_phase {
                    return Err(error(
                        "42601",
                        "\"slot_name\" and \"two_phase\" cannot be altered at the same time",
                    ));
                }
            }
        }
        if disable_two_phase || options.failover.is_some() {
            self.publisher(
                row,
                PublisherOperation::AlterSlot {
                    disable_two_phase,
                    failover: options.failover,
                },
                control,
            )?;
        }
        row.apply(options);
        Ok(())
    }

    pub(super) fn alter(
        &self,
        name: &str,
        row: &mut StoredSubscription,
        action: Action,
        in_block: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        self.require_password_privilege(row.password_required)?;
        match action {
            Action::Options(options) => self.set_options(row, &options, in_block, control)?,
            Action::Connection(connection) => {
                row.connection = connection;
                self.check_connection(row, control)?;
            }
            Action::Publications {
                action,
                publications,
                refresh: requested,
                copy_data,
            } => {
                change_publications(name, row, action, publications, control)?;
                if requested {
                    self.publisher(
                        row,
                        refresh(row, Some(action), Ok(copy_data), in_block)?,
                        control,
                    )?;
                }
            }
            Action::InvalidOptions {
                refresh: false,
                error,
            } => return Err((*error).into()),
            action @ (Action::Refresh { .. } | Action::InvalidOptions { refresh: true, .. }) => {
                let copy_data = match action {
                    Action::Refresh { copy_data } => Ok(copy_data),
                    Action::InvalidOptions { error, .. } => Err((*error).into()),
                    _ => unreachable!(),
                };
                self.publisher(row, refresh(row, None, copy_data, in_block)?, control)?;
            }
            Action::Enabled(enabled) => {
                if enabled && row.slot_name.is_none() {
                    return Err(prerequisite(
                        "cannot enable subscription that does not have a slot name",
                    ));
                }
                row.enabled = enabled;
            }
            Action::Skip(lsn) => {
                if lsn != 0 {
                    let command = Command::Progress {
                        name: &row.origin_name(),
                        flush: false,
                    };
                    if let Value::LogSequenceNumber(remote) = self
                        .registry
                        .origin_progress()
                        .run(self.registry, command)?
                    {
                        if lsn < remote.0 {
                            return Err(error(
                                "22023",
                                format!(
                                    "skip WAL location (LSN {}) must be greater than origin LSN {remote}",
                                    LogSequenceNumber(lsn)
                                ),
                            ));
                        }
                    }
                }
                row.skip_lsn = lsn;
            }
            Action::Owner(_) | Action::Create { .. } | Action::Rename(_) | Action::Drop { .. } => {
                unreachable!("handled by the identity operation")
            }
        }
        Ok(())
    }
}
