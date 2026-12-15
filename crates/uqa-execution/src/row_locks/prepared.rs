//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database-wide admission, visibility and ownership of two-phase transactions.
//! Publish only after storage has accepted the complete record. A failed finish
//! leaves the original entry and all of its locks in place.

mod admission;
pub(super) use admission::Admission;
mod locks;
use super::RowLockManager;
pub use locks::Participant;
pub type Reader = Box<dyn Fn() -> Result<Vec<Arc<Participant>>, SQLError> + Send + Sync>;
use locks::Registered;
use parking_lot::RwLock;
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};
use uqa_core::memory::ProductionControl;
use uqa_sql::{
    semantics::parameters::catalog::{
        DEFAULT_MAX_PREPARED_TRANSACTIONS, MAX_PREPARED_TRANSACTIONS_SETTING,
    },
    SQLError,
};
use uqa_storage::two_phase::{PreparedTransaction, GID_SIZE};

/// `PostgreSQL` reports a blocker without an attached process as PID zero.
pub(super) const BLOCKER_PID: i32 = 0;

#[derive(Default)]
pub(super) struct Directory {
    capacity: OnceLock<usize>,
    recovered: OnceLock<()>,
    access: admission::Access,
    entries: RwLock<BTreeMap<String, Registered>>,
}

impl RowLockManager {
    pub fn prepared_capacity(&self) -> Option<usize> {
        self.prepared.capacity.get().copied()
    }

    /// All clients of one database use the server setting chosen at startup.
    pub fn start_prepared_transactions(&self, requested: Option<usize>) -> Result<usize, SQLError> {
        let actual = self.prepared.access.start(
            self,
            requested.unwrap_or(DEFAULT_MAX_PREPARED_TRANSACTIONS as usize),
        )?;
        if requested.is_some_and(|limit| limit != actual) {
            return Err(SQLError::Routine {
                sqlstate: "55000".into(),
                message: format!(
                    "{MAX_PREPARED_TRANSACTIONS_SETTING} is already set to {actual} for this database"
                ),
            });
        }
        Ok(actual)
    }

    /// Reconstruct detached owners before the first client can acquire a
    /// conflicting grant. A failed read installs none of the recovered set.
    pub fn recover_prepared_transactions(
        &self,
        read: impl FnOnce() -> Result<Vec<Arc<Participant>>, SQLError>,
        open: impl FnOnce() -> Result<Reader, SQLError>,
    ) -> Result<(), SQLError> {
        self.prepared.access.recover(self, read, open)
    }

    fn restore_directory(&self, pending: Vec<Arc<Participant>>) -> Result<(), SQLError> {
        let capacity = self.prepared_capacity().expect("initialized database");
        if pending.len() > capacity {
            return Err(SQLError::Routine {
                sqlstate: "55000".into(),
                message: format!(
                    "{} prepared transactions exceed {MAX_PREPARED_TRANSACTIONS_SETTING} ({capacity})",
                    pending.len()
                ),
            });
        }
        let mut owners = std::collections::BTreeSet::new();
        let mut xids = std::collections::BTreeSet::new();
        for entry in &pending {
            if entry.header.global_id.len() >= GID_SIZE
                || !owners.insert(&entry.header.global_id)
                || !entry.holds(entry.header.transaction.get())
                || entry.xids().any(|xid| !xids.insert(xid))
            {
                return Err(SQLError::Routine {
                    sqlstate: "XX001".into(),
                    message: "invalid prepared transaction owner".to_string(),
                });
            }
        }
        if let Some(latest) = xids.into_iter().reduce(|a, b| {
            if super::transaction_locks::older_xid(a, b) == a {
                b
            } else {
                a
            }
        }) {
            #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
            if let Some(native) = self.coordinator()? {
                native
                    .reserve_prepared_xid(latest)
                    .map_err(SQLError::Internal)?;
            }
            let _ = self.next_transaction_xid.fetch_update(
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
                |next| {
                    (super::transaction_locks::older_xid(latest, next) == next)
                        .then(|| super::transaction_locks::following_xid(latest))
                },
            );
        }
        let previous = std::mem::take(&mut *self.prepared.entries.write());
        for owner in previous.into_values() {
            owner.release(self);
        }
        *self.prepared.entries.write() = pending
            .into_iter()
            .map(|entry| (entry.header.global_id.clone(), entry.register(self)))
            .collect();
        Ok(())
    }

    pub(crate) fn prepared_transactions(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<impl Iterator<Item = Arc<PreparedTransaction>> + Send + use<>, SQLError> {
        let _snapshot = self.prepared_admission()?;
        let entries = self.prepared.entries.read();
        let memory = control.reserve(
            entries
                .len()
                .saturating_mul(std::mem::size_of::<Arc<PreparedTransaction>>()),
        )?;
        let mut snapshot = Vec::with_capacity(entries.len());
        for entry in entries.values() {
            control.check()?;
            snapshot.push(Arc::clone(&entry.participant.header));
        }
        Ok(snapshot.into_iter().inspect(move |_| {
            let _retained = &memory;
        }))
    }

    pub(crate) fn detached_locks(&self) -> Result<Vec<Arc<Participant>>, SQLError> {
        let _snapshot = self.prepared_admission()?;
        Ok(self
            .prepared
            .entries
            .read()
            .values()
            .map(|held| Arc::clone(&held.participant))
            .collect())
    }

    pub(super) fn has_prepared_owners(&self) -> bool {
        !self.prepared.entries.read().is_empty()
    }

    pub(super) fn prepared_blocks(&self, wait: &super::ObservedLock) -> bool {
        self.prepared.entries.read().values().any(|held| {
            held.participant
                .visible_locks()
                .any(|(target, mode)| target == wait.target && mode.conflicts_with(wait.mode))
        })
    }

    pub(super) fn prepared_blocker(&self, session: u64) -> Option<i32> {
        self.prepared
            .entries
            .read()
            .values()
            .any(|held| held.session == session)
            .then_some(BLOCKER_PID)
    }

    pub(super) fn with_prepared_xids<T>(
        &self,
        read: impl FnOnce(&mut dyn Iterator<Item = u32>) -> T,
    ) -> T {
        let entries = self.prepared.entries.read();
        let mut xids = entries.values().flat_map(|held| held.participant.xids());
        read(&mut xids)
    }

    pub(super) fn prepared_holds_xid(&self, xid: u32) -> bool {
        self.prepared
            .entries
            .read()
            .values()
            .any(|held| held.participant.holds(xid))
    }

    pub fn prepare_transaction(
        &self,
        session: u64,
        header: PreparedTransaction,
        publish: impl FnOnce(&Arc<Participant>) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let gid = &header.global_id;
        if gid.len() >= GID_SIZE {
            return Err(SQLError::Routine {
                sqlstate: "22023".into(),
                message: format!("transaction identifier \"{gid}\" is too long"),
            });
        }
        let capacity = self.start_prepared_transactions(None)?;
        if capacity == 0 {
            return Err(SQLError::Diagnostic {
                sqlstate: "55000".into(),
                message: "prepared transactions are disabled".into(),
                detail: None,
                hint: Some(format!(
                    "Set \"{MAX_PREPARED_TRANSACTIONS_SETTING}\" to a nonzero value."
                )),
            });
        }
        let _change = self.prepared.access.transition(self)?;
        let admission = self.prepared_admission()?;
        let entries = self.prepared.entries.read();
        if entries.contains_key(gid) {
            return Err(SQLError::Routine {
                sqlstate: "42710".into(),
                message: format!("transaction identifier \"{gid}\" is already in use"),
            });
        }
        if entries.len() >= capacity {
            return Err(SQLError::Diagnostic {
                sqlstate: "53200".into(),
                message: "maximum number of prepared transactions reached".into(),
                detail: None,
                hint: Some(format!(
                    "Increase \"{MAX_PREPARED_TRANSACTIONS_SETTING}\" (currently {capacity})."
                )),
            });
        }
        let key = gid.clone();
        drop(entries);
        let participant = Arc::new(Participant::capture(self, session, header)?);
        // Invalidate before publication. A process which dies after the
        // journal commit cannot leave another process using an old snapshot.
        admission.invalidate(false)?;
        publish(&participant)?;
        let owner = participant.register(self);
        self.prepared.entries.write().insert(key, owner);
        Ok(())
    }

    pub fn finish_prepared_transaction(
        &self,
        gid: &str,
        owner: u32,
        superuser: bool,
        database: u32,
        publish: impl FnOnce(&Participant) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let _change = self.prepared.access.transition(self)?;
        let admission = self.prepared_admission()?;
        let entries = self.prepared.entries.read();
        let held = entries.get(gid).ok_or_else(|| SQLError::Routine {
            sqlstate: "42704".into(),
            message: format!("prepared transaction with identifier \"{gid}\" does not exist"),
        })?;
        let participant = Arc::clone(&held.participant);
        drop(entries);
        let header = &participant.header;
        if header.owner != owner && !superuser {
            return Err(SQLError::Diagnostic {
                sqlstate: "42501".into(),
                message: "permission denied to finish prepared transaction".into(),
                detail: None,
                hint: Some("Must be superuser or the user that prepared the transaction.".into()),
            });
        }
        if header.database != database {
            return Err(SQLError::Diagnostic {
                sqlstate: "0A000".into(),
                message: "prepared transaction belongs to another database".into(),
                detail: None,
                hint: Some(
                    "Connect to the database where the transaction was prepared to finish it."
                        .into(),
                ),
            });
        }
        // A second-phase commit itself takes ordinary SQL locks. Readers
        // consult the committed journal during it and never wait for its SQL.
        admission.invalidate(true)?;
        drop(admission);
        let result = publish(&participant);
        let snapshot = self.prepared.access.enter(self)?;
        snapshot.invalidate(false)?;
        result?;
        let held = self.prepared.entries.write().remove(gid);
        if let Some(held) = held {
            held.release(self);
        }
        Ok(())
    }
}
