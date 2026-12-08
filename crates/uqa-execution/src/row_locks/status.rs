//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Live heavyweight lock records, keyed by the backend that owns or is waiting for the lock.

use super::{Arc, RelationLockMode, RowLockManager, SQLError, TransactionLockId};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LockTarget {
    Relation(Arc<str>),
    RelationOid(u32),
    Tuple(super::TupleLockTag),
    CatalogTuple { relation: u32, row: u64 },
    Index([u8; 16]),
    SharedObject { class: u32, oid: u32 },
    Transaction(TransactionLockId),
}

impl LockTarget {
    pub fn wait_event(&self) -> uqa_sql::catalog::wait_events::BackendWait {
        use uqa_sql::catalog::wait_events::BackendWait;
        match self {
            Self::Relation(_) | Self::RelationOid(_) | Self::Index(_) => BackendWait::Relation,
            Self::Tuple(_) | Self::CatalogTuple { .. } => BackendWait::Tuple,
            Self::SharedObject { .. } => BackendWait::Object,
            Self::Transaction(TransactionLockId::Virtual(_)) => BackendWait::VirtualXID,
            Self::Transaction(TransactionLockId::Assigned(_)) => BackendWait::TransactionID,
        }
    }
    pub(super) fn object_address(bytes: &[u8]) -> Option<(u32, u32)> {
        let address: [u8; 8] = bytes.strip_prefix(b"\xffshared-object")?.try_into().ok()?;
        Some((
            u32::from_be_bytes(address[..4].try_into().expect("class OID")),
            u32::from_be_bytes(address[4..].try_into().expect("object OID")),
        ))
    }

    /// Decode only SQL-visible lock identities. Private coordination resources have no heavyweight SQL lock tag.
    pub(super) fn relation(bytes: &[u8]) -> Option<Self> {
        if let Ok(name) = std::str::from_utf8(bytes) {
            return Some(Self::Relation(Arc::from(name)));
        }
        if let Some(target) = super::TupleWaitTarget::decode(bytes) {
            return Some(match target {
                super::TupleWaitTarget::Stored(tag) => Self::Tuple(tag),
                super::TupleWaitTarget::Catalog { relation, row } => {
                    Self::CatalogTuple { relation, row }
                }
            });
        }
        if let Some(id) = bytes.strip_prefix(b"\xffindex") {
            return Some(Self::Index(id.try_into().ok()?));
        }
        let (class, oid) = Self::object_address(bytes)?;
        Some(if class == uqa_sql::catalog::dependencies::RELATION_CLASS {
            Self::RelationOid(oid)
        } else {
            Self::SharedObject { class, oid }
        })
    }
}

#[derive(Clone, Debug)]
pub struct ObservedLock {
    pub pid: i32,
    pub target: LockTarget,
    pub mode: RelationLockMode,
    pub fastpath: bool,
    /// Unix microseconds at the start of an outstanding wait. A granted lock has no wait start.
    pub wait_started: Option<i64>,
}

impl ObservedLock {
    /// Only relation and index tags can use a relation fast-path slot.
    pub(super) fn relation(
        pid: i32,
        target: LockTarget,
        mode: RelationLockMode,
        fastpath: bool,
        wait_started: Option<i64>,
    ) -> Self {
        let fastpath = fastpath
            && matches!(
                target,
                LockTarget::RelationOid(_) | LockTarget::Relation(_) | LockTarget::Index(_)
            );
        Self {
            pid,
            target,
            mode,
            fastpath,
            wait_started,
        }
    }

    pub(super) fn transaction(pid: i32, id: TransactionLockId) -> Self {
        Self {
            pid,
            target: LockTarget::Transaction(id),
            mode: RelationLockMode::Exclusive,
            fastpath: matches!(id, TransactionLockId::Virtual(_)),
            wait_started: None,
        }
    }

    pub(super) fn transaction_wait(pid: i32, xid: u32, started: i64) -> Self {
        Self {
            pid,
            target: LockTarget::Transaction(TransactionLockId::Assigned(xid)),
            mode: RelationLockMode::Share,
            fastpath: false,
            wait_started: Some(started),
        }
    }
}

impl RowLockManager {
    pub fn observed_locks(&self) -> Result<Vec<ObservedLock>, SQLError> {
        if let Some(coordinator) = self.coordinator()? {
            return coordinator.observed_locks().map_err(SQLError::Internal);
        }
        let state = self.state.lock();
        let mut locks = Vec::new();
        for (&session, backend) in &state.backends {
            if let Some((xid, started)) = backend.wait {
                locks.push(ObservedLock::transaction_wait(backend.pid, xid, started));
            }
            locks.extend(
                backend
                    .transaction_ids()
                    .map(|id| ObservedLock::transaction(backend.pid, id)),
            );
            for (&table, wait) in state
                .waiting_relations
                .for_session(session)
                .into_iter()
                .flatten()
            {
                if let Some(target) = LockTarget::relation(&self.relation_bytes(table)) {
                    locks.push(ObservedLock::relation(
                        backend.pid,
                        target,
                        wait.mode,
                        false,
                        Some(wait.started),
                    ));
                }
            }
        }
        for (&table, holders) in &state.relations {
            if let Some(target) = LockTarget::relation(&self.relation_bytes(table)) {
                for holder in holders {
                    if let Some(owner) = state.backends.get(&holder.session_id) {
                        locks.extend(holder.acquisitions.iter().map(|a| {
                            ObservedLock::relation(
                                owner.pid,
                                target.clone(),
                                a.mode,
                                a.fastpath,
                                None,
                            )
                        }));
                    }
                }
            }
        }
        Ok(locks)
    }
}
