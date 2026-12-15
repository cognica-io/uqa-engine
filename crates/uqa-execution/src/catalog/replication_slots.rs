//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Administer the local replication log and the backend-owned slot set
//! through one publication lock. Slot changes survive SQL transaction undo.

mod activity;
mod arguments;
pub use activity::{register_receiver, register_sender};
mod projection;
pub use projection::stream;
pub(crate) use projection::{record, rows, scalar};

use super::{
    context::CatalogContext,
    replication_origins::progress::{Reader, CAPACITY as ORIGIN_CAPACITY},
};
use crate::{row_locks::origins::OriginGuard, storage_errors::storage_error};
use uqa_core::{
    clock_timestamp_micros,
    replication_slot::{SlotName, DEFAULT_MAX_REPLICATION_SLOTS},
    LogSequenceNumber,
};
use uqa_sql::{
    ast::RoleAttribute, catalog::replication_slots::slot_name,
    semantics::parameters::catalog::MAX_REPLICATION_SLOTS_SETTING, SQLError,
};
use uqa_storage::replication_log::{
    slots::{OutputPlugin, Slot, SlotChange, Source},
    ReplicationLog,
};

#[derive(Clone, Copy)]
struct Observed {
    slot: Slot,
    inactive_since: i64,
    temporary_owner: Option<i32>,
    sender: Option<i32>,
}

struct Snapshot<'a> {
    guard: OriginGuard<'a>,
    reader: Reader<'a>,
    log: ReplicationLog,
    temporary: Vec<(i32, Slot)>,
    senders: Vec<(LogSequenceNumber, i32)>,
    releases: Vec<crate::row_locks::slot_activity::Release>,
}

fn error(code: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: code.into(),
        message: message.into(),
    }
}

fn missing(name: &str) -> SQLError {
    error(
        "42704",
        format!("replication slot \"{name}\" does not exist"),
    )
}

fn replication_role(context: &CatalogContext<'_>) -> Result<bool, SQLError> {
    let view = context.catalog_read_view();
    let roles = &view.snapshot().definitions.roles;
    let active = context.current_role();
    let role = &roles[active.require_name(roles)?];
    Ok(role.has(RoleAttribute::Superuser) || role.has(RoleAttribute::Replication))
}

fn authorize(context: &CatalogContext<'_>) -> Result<(), SQLError> {
    if replication_role(context)? {
        return Ok(());
    }
    Err(SQLError::Diagnostic {
        sqlstate: "42501".into(),
        message: "permission denied to use replication slots".into(),
        detail: Some("Only roles with the REPLICATION attribute may use replication slots.".into()),
        hint: None,
    })
}

fn logical_creation(slot: Slot) -> Result<LogSequenceNumber, SQLError> {
    if slot.logical.is_none() {
        let name = slot.name.as_str();
        return Err(error(
            "55000",
            format!(r#"replication slot "{name}" is not a logical replication slot"#),
        ));
    }
    Ok(slot.creation)
}

impl crate::catalog::activity::wal::Sender {
    /// Report activity using the creation record protected by this sender's slot claim.
    pub fn report_decoding(
        &self,
        database: &crate::cumulative::DatabaseStatistics,
        event: crate::cumulative::replication_slots::ReplicationSlotActivity,
    ) -> Result<(), SQLError> {
        let slot = self
            .slot
            .ok_or_else(|| error("55000", "WAL sender has no replication slot"))?;
        database.report_slot(logical_creation(slot)?, event);
        Ok(())
    }
}

/// Record a decoder event while the slot identity is protected against replacement.
pub fn report_activity(
    context: &CatalogContext<'_>,
    name: &str,
    event: crate::cumulative::replication_slots::ReplicationSlotActivity,
) -> Result<(), SQLError> {
    authorize(context)?;
    let snapshot = Snapshot::read(context)?;
    let active = snapshot.acquire(name)?;
    let creation = logical_creation(active.slot)?;
    let stats = crate::catalog::projection::cumulative_statistics::server::required(
        context.session.statistics(),
    )?;
    stats.report_slot(creation, event);
    Ok(())
}

impl<'a> Snapshot<'a> {
    fn read(context: &'a CatalogContext<'_>) -> Result<Self, SQLError> {
        let (store, cancel) = context.session.replication_store()?;
        let session = context
            .session
            .backend_session_id()
            .ok_or_else(|| SQLError::Internal("missing replication slot session".into()))?;
        let guard = context.locks.lock_origins(session, cancel)?;
        let reader = store.open(cancel)?;
        let log = reader.read()?;
        let temporary = guard.temporary_slots()?;
        let senders = activity::slot_owners(context)?;
        let releases = guard.slot_releases(&log)?;
        let snapshot = Self {
            guard,
            reader,
            log,
            temporary,
            senders,
            releases,
        };
        if let Some(stats) = context.session.statistics() {
            stats.retain_slots(|creation| snapshot.slots().any(|s| s.slot.creation == creation));
        }
        Ok(snapshot)
    }

    fn slots(&self) -> impl Iterator<Item = Observed> + '_ {
        self.log
            .output_slots()
            .map(|slot| Observed {
                slot,
                inactive_since: self
                    .releases
                    .iter()
                    .find(|entry| entry.matches(slot))
                    .map_or(slot.inactive_since, |entry| entry.at),
                temporary_owner: None,
                sender: self
                    .senders
                    .iter()
                    .find(|(id, _)| *id == slot.creation)
                    .map(|&(_, pid)| pid),
            })
            .chain(self.temporary.iter().map(|&(pid, slot)| Observed {
                slot,
                inactive_since: slot.inactive_since,
                temporary_owner: Some(pid),
                sender: None,
            }))
    }

    fn lookup(&self, name: &str) -> Option<Observed> {
        self.slots().find(|s| s.slot.name.as_str() == name)
    }

    fn acquire(&self, name: &str) -> Result<Observed, SQLError> {
        let found = self.lookup(name).ok_or_else(|| missing(name))?;
        if let Some(pid) = found.sender.or(found.temporary_owner) {
            if pid != self.guard.backend_pid()? {
                return Err(error(
                    "55006",
                    format!("replication slot \"{name}\" is active for PID {pid}"),
                ));
            }
        }
        Ok(found)
    }

    fn publish(&mut self, change: SlotChange) -> Result<(), SQLError> {
        let image = std::mem::take(&mut self.log)
            .change_slot(change, ORIGIN_CAPACITY)
            .map_err(|e| storage_error("change replication slot", &e))?;
        self.log = image
            .read(ORIGIN_CAPACITY)
            .map_err(|e| storage_error("recover replication slots", &e))?;
        self.reader.install(image)
    }

    fn replace_temporary(&self, name: SlotName, replacement: Option<Slot>) -> Result<(), SQLError> {
        let own = self.guard.backend_pid()?;
        let mut entries: Vec<_> = self
            .temporary
            .iter()
            .filter(|(pid, _)| *pid == own)
            .map(|(_, slot)| *slot)
            .collect();
        match entries.iter().position(|s| s.name == name) {
            Some(index) => match replacement {
                None => {
                    entries.remove(index);
                }
                Some(slot) => entries[index] = slot,
            },
            None => {
                if let Some(slot) = replacement {
                    entries.push(slot);
                }
            }
        }
        self.guard.set_temporary_slots(entries)
    }

    fn create(
        &mut self,
        name: &str,
        temporary: bool,
        source: impl FnOnce() -> Result<Source, SQLError>,
    ) -> Result<Slot, SQLError> {
        let key = slot_name(name)?;
        if self.lookup(name).is_some() {
            return Err(error(
                "42710",
                format!("replication slot \"{name}\" already exists"),
            ));
        }
        if self.slots().count() >= DEFAULT_MAX_REPLICATION_SLOTS {
            return Err(SQLError::Diagnostic {
                sqlstate: "53400".into(),
                message: "all replication slots are in use".into(),
                detail: None,
                hint: Some(format!(
                    "Free one or increase \"{MAX_REPLICATION_SLOTS_SETTING}\"."
                )),
            });
        }
        let source = source()?;
        let now = clock_timestamp_micros();
        if temporary {
            self.publish(SlotChange::Reserve)?;
            let slot = source.create(key, self.log.position_at_end(), now);
            self.replace_temporary(key, Some(slot))?;
            Ok(slot)
        } else {
            self.publish(SlotChange::Create {
                name: key,
                source,
                now,
            })?;
            self.lookup(name)
                .map(|observed| observed.slot)
                .ok_or_else(|| SQLError::Internal("created slot missing from publication".into()))
        }
    }

    fn remove(&mut self, name: &str) -> Result<Slot, SQLError> {
        let observed = self.acquire(name)?;
        let slot = observed.slot;
        if observed.temporary_owner.is_some() {
            self.replace_temporary(slot.name, None)?;
        } else {
            self.publish(SlotChange::Drop(slot.name))?;
        }
        Ok(slot)
    }

    fn advance(&mut self, name: &str, requested: LogSequenceNumber) -> Result<Slot, SQLError> {
        if requested.0 == 0 {
            return Err(error("22023", "invalid target WAL LSN"));
        }
        let observed = self.acquire(name)?;
        let mut slot = observed.slot;
        let current = slot.progress().ok_or_else(|| SQLError::Diagnostic {
            sqlstate: "55000".into(),
            message: format!("replication slot \"{name}\" cannot be advanced"),
            detail: Some(
                "This slot has never previously reserved WAL, or it has been invalidated.".into(),
            ),
            hint: None,
        })?;
        let position = requested.min(self.log.position_at_end());
        if position < current {
            return Err(error(
                "55000",
                format!("cannot advance replication slot to {position}, minimum is {current}"),
            ));
        }
        let now = clock_timestamp_micros();
        if observed.temporary_owner.is_some() {
            slot.advance(position)
                .map_err(|e| storage_error("advance temporary slot", &e))?;
            slot.inactive_since = now;
            self.replace_temporary(slot.name, Some(slot))?;
            Ok(slot)
        } else {
            self.publish(SlotChange::Advance {
                name: slot.name,
                position,
                now,
            })?;
            Ok(self.acquire(name)?.slot)
        }
    }
}
