//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! One backend may apply transactions for one origin. The claim follows the
//! backend lifetime. The progress log is independent of the origin name tuple.

use super::{missing, OriginRegistry, OriginTarget};
use crate::row_locks::{
    origins::{Attachment, OriginGuard},
    RowLockManager,
};
use crate::storage_errors::storage_error;
use parking_lot::RwLock;
use uqa_core::{CancellationToken, LogSequenceNumber, Value};
use uqa_sql::{
    catalog::replication_origins::ReplicationOriginID,
    semantics::parameters::catalog::{
        DEFAULT_MAX_ACTIVE_REPLICATION_ORIGINS, MAX_ACTIVE_REPLICATION_ORIGINS_SETTING,
    },
    SQLError,
};
use uqa_storage::{
    replication_log::{Change, ReplicationImage, ReplicationLog, Stamp},
    CatalogFacade, PersistentStorageBackend, PersistentStorageSession, StorageBackendError,
};

pub const CAPACITY: usize = DEFAULT_MAX_ACTIVE_REPLICATION_ORIGINS as usize;

#[derive(Clone, Copy)]
pub enum Store<'a> {
    Memory(&'a RwLock<ReplicationImage>),
    Persistent(&'a dyn PersistentStorageBackend),
}

pub(in crate::catalog) enum Reader<'a> {
    Memory(&'a RwLock<ReplicationImage>),
    Persistent(PersistentStorageSession),
}

fn failure(error: StorageBackendError) -> SQLError {
    storage_error("replication origin progress", &error)
}

impl<'a> Store<'a> {
    pub(in crate::catalog) fn open(
        self,
        cancel: &CancellationToken,
    ) -> Result<Reader<'a>, SQLError> {
        match self {
            Self::Memory(state) => Ok(Reader::Memory(state)),
            Self::Persistent(backend) => backend
                .open_session_with_cancellation(cancel)
                .map(Reader::Persistent)
                .map_err(failure),
        }
    }

    pub fn read(self, cancel: &CancellationToken) -> Result<ReplicationLog, SQLError> {
        self.open(cancel)?.read()
    }
}

impl Reader<'_> {
    pub(in crate::catalog) fn read(&self) -> Result<ReplicationLog, SQLError> {
        match self {
            Self::Memory(state) => state.read().read(CAPACITY),
            Self::Persistent(session) => ReplicationLog::read(session.catalog.as_ref(), CAPACITY),
        }
        .map_err(failure)
    }

    fn publish(
        &self,
        log: ReplicationLog,
        id: ReplicationOriginID,
        change: Change,
    ) -> Result<(), SQLError> {
        let image = log.append(id.number(), change, CAPACITY).map_err(failure)?;
        self.install(image)
    }

    pub(in crate::catalog) fn install(&self, image: ReplicationImage) -> Result<(), SQLError> {
        match self {
            Self::Memory(state) => *state.write() = image,
            Self::Persistent(session) => {
                image.publish(session.catalog.as_ref()).map_err(failure)?;
            }
        }
        Ok(())
    }
}

pub struct Progress<'a> {
    pub locks: &'a RowLockManager,
    pub session: u64,
    pub cancel: &'a CancellationToken,
    pub store: Store<'a>,
}

#[derive(Clone, Copy)]
pub enum Command<'a> {
    Setup(&'a str),
    Reset,
    IsSetup,
    SessionProgress { flush: bool },
    SetTransaction(Option<Stamp>),
    Advance(&'a str, LogSequenceNumber),
    Progress { name: &'a str, flush: bool },
}

fn prerequisite(message: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "55000".into(),
        message: message.into(),
    }
}

fn unattached() -> SQLError {
    prerequisite("no replication origin is configured")
}

fn in_use(id: ReplicationOriginID, pid: i32, dropping: bool) -> SQLError {
    let number = id.oid();
    SQLError::Routine {
        sqlstate: "55006".into(),
        message: if dropping {
            format!("could not drop replication origin with ID {number}, in use by PID {pid}")
        } else {
            format!("replication origin with ID {number} is already active for PID {pid}")
        },
    }
}

fn capacity_error(id: ReplicationOriginID) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "53400".into(),
        message: format!(
            "could not find free replication state slot for replication origin with ID {}",
            id.oid()
        ),
        detail: None,
        hint: Some(format!(
            "Increase \"{MAX_ACTIVE_REPLICATION_ORIGINS_SETTING}\" and try again."
        )),
    }
}

impl<'a> Progress<'a> {
    fn lock(&self) -> Result<OriginGuard<'a>, SQLError> {
        self.locks.lock_origins(self.session, self.cancel)
    }

    fn position(&self, id: ReplicationOriginID, _flush: bool) -> Result<Value, SQLError> {
        // Catalog writes use the provider's synchronous publication boundary.
        // There is no buffered origin record to flush separately.
        let log = self.store.read(self.cancel)?;
        Ok(log
            .position(id.number())
            .filter(|p| p.remote.0 != 0)
            .map_or(Value::Null, |p| Value::LogSequenceNumber(p.remote)))
    }

    pub fn run(
        &self,
        registry: &impl OriginRegistry,
        command: Command<'_>,
    ) -> Result<Value, SQLError> {
        let id = |name: &str| {
            registry
                .origins()
                .get(name)
                .copied()
                .ok_or_else(|| missing(name))
        };
        match command {
            Command::IsSetup => {
                return Ok(Value::Bool(
                    self.locks.origin_attachment(self.session).is_some(),
                ))
            }
            Command::Progress { name, flush } => return self.position(id(name)?, flush),
            Command::SessionProgress { flush } => {
                let attachment = self
                    .locks
                    .origin_attachment(self.session)
                    .ok_or_else(unattached)?;
                return self.position(attachment.id, flush);
            }
            Command::Reset => {
                let guard = self.lock()?;
                guard.attached().ok_or_else(unattached)?;
                guard.attach(None)?;
            }
            Command::SetTransaction(stamp) => {
                let guard = self.lock()?;
                if let Some(active) = guard.attached() {
                    let mut next = Attachment::new(active.id);
                    if let Some(stamp) = stamp {
                        next.stamp = stamp;
                    }
                    guard.attach(Some(next))?;
                } else if stamp.is_some() {
                    return Err(unattached());
                }
            }
            Command::Setup(name) | Command::Advance(name, _) => {
                // An explicit advance locks the catalog before resolving the
                // name. Release the relation lock after publishing the record.
                let _relation = matches!(command, Command::Advance(..))
                    .then(|| {
                        super::lock_catalog(
                            registry,
                            crate::row_locks::RelationLockMode::RowExclusive,
                        )
                    })
                    .transpose()?;
                let selected = id(name)?;
                let _claim = super::lock_origin(
                    registry,
                    selected,
                    crate::row_locks::RelationLockMode::AccessShare,
                )?;
                let id = id(name)?;
                if selected != id {
                    return Err(missing(name));
                }
                let guard = self.lock()?;
                if matches!(command, Command::Setup(_)) && guard.attached().is_some() {
                    return Err(prerequisite(
                        "cannot setup replication origin when one is already setup",
                    ));
                }
                if let Some(pid) = guard.owner(id)? {
                    return Err(in_use(id, pid, false));
                }
                let store = self.store.open(self.cancel)?;
                let log = store.read()?;
                let registered = log.position(id.number()).is_some();
                if !registered && log.positions().count() >= CAPACITY {
                    return Err(capacity_error(id));
                }
                if let Command::Advance(_, remote) = command {
                    store.publish(log, id, Change::Set(remote))?;
                } else {
                    if !registered {
                        store.publish(log, id, Change::Set(LogSequenceNumber(0)))?;
                    }
                    guard.attach(Some(Attachment::new(id)))?;
                }
            }
        }
        Ok(Value::Void)
    }

    pub(super) fn retire(
        &self,
        registry: &impl OriginRegistry,
        id: ReplicationOriginID,
        target: OriginTarget,
    ) -> Result<(), SQLError> {
        let _guard = loop {
            let guard = self.lock()?;
            let Some(pid) = guard.owner(id)? else {
                break guard;
            };
            match target {
                OriginTarget::Standalone => return Err(in_use(id, pid, true)),
                OriginTarget::Subscription => {
                    registry.with_origin_drop_wait(|| guard.wait_for_release(self.cancel))?;
                }
            }
        };
        // PostgreSQL clears progress independently of the transactional
        // name tuple, including when DROP SUBSCRIPTION is later rolled back.
        let store = self.store.open(self.cancel)?;
        let log = store.read()?;
        if log.position(id.number()).is_some() {
            store.publish(log, id, Change::Drop)?;
        }
        Ok(())
    }

    /// Stage the local record alongside the write set. Only a committed memory
    /// transaction installs its candidate. An aborted writer publishes separately.
    pub fn prepare(
        &self,
        xid: u32,
        catalog: Option<&dyn CatalogFacade>,
    ) -> Result<Option<Publication<'a>>, SQLError> {
        let Some(active) = self.locks.origin_attachment(self.session) else {
            return Ok(None);
        };
        let guard = self.lock()?;
        let log = self.store.read(self.cancel)?;
        let image = log
            .append(
                active.id.number(),
                Change::Finish {
                    xid,
                    stamp: active.stamp,
                },
                CAPACITY,
            )
            .map_err(failure)?;
        let memory = match self.store {
            Store::Memory(state) => Some((state, image)),
            Store::Persistent(_) => {
                image
                    .publish(catalog.ok_or_else(|| {
                        SQLError::Internal("missing origin publication catalog".into())
                    })?)
                    .map_err(failure)?;
                None
            }
        };
        Ok(Some(Publication {
            _guard: guard,
            memory,
        }))
    }

    pub fn abort(&self, xid: u32) -> Result<(), SQLError> {
        let Some(active) = self.locks.origin_attachment(self.session) else {
            return Ok(());
        };
        let _guard = self.lock()?;
        let store = self.store.open(self.cancel)?;
        store.publish(
            store.read()?,
            active.id,
            Change::Finish {
                xid,
                stamp: active.stamp,
            },
        )
    }
}

pub struct Publication<'a> {
    _guard: OriginGuard<'a>,
    memory: Option<(&'a RwLock<ReplicationImage>, ReplicationImage)>,
}

impl Publication<'_> {
    pub fn commit(self) {
        if let Some((state, image)) = self.memory {
            *state.write() = image;
        }
    }
}

impl<'a> Command<'a> {
    pub(crate) fn from_call(
        operation: uqa_sql::catalog::builtin_routines::BackendFunction,
        args: &'a [Value],
    ) -> Result<Option<Self>, SQLError> {
        use uqa_sql::catalog::builtin_routines::BackendFunction as F;
        if operation.entry().argument_types.len() != args.len() {
            return Err(SQLError::BadArity {
                name: operation.entry().name.into(),
                expected: operation.entry().argument_types.len().to_string(),
                actual: args.len(),
            });
        }
        if args.iter().any(|arg| matches!(arg, Value::Null)) {
            return Ok(None);
        }
        Ok(Some(match (operation, args) {
            (F::SetupReplicationOriginSession, [Value::Str(name)]) => Self::Setup(name),
            (F::ResetReplicationOriginSession, []) => Self::Reset,
            (F::ReplicationOriginSessionIsSetup, []) => Self::IsSetup,
            (F::ReplicationOriginSessionProgress, [Value::Bool(flush)]) => {
                Self::SessionProgress { flush: *flush }
            }
            (
                F::SetupReplicationOriginTransaction,
                [Value::LogSequenceNumber(remote), Value::Temporal(uqa_core::TemporalValue::TimestampTz { postgres_micros })],
            ) => Self::SetTransaction(Some(Stamp {
                remote: *remote,
                timestamp: *postgres_micros,
            })),
            (F::ResetReplicationOriginTransaction, []) => Self::SetTransaction(None),
            (F::AdvanceReplicationOrigin, [Value::Str(name), Value::LogSequenceNumber(remote)]) => {
                Self::Advance(name, *remote)
            }
            (F::ReplicationOriginProgress, [Value::Str(name), Value::Bool(flush)]) => {
                Self::Progress {
                    name,
                    flush: *flush,
                }
            }
            _ => {
                return Err(SQLError::TypeMismatch(format!(
                    "invalid arguments for {}",
                    operation.entry().name
                )))
            }
        }))
    }
}
