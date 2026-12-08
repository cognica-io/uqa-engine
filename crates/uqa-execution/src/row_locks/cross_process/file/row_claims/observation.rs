//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Take one snapshot of native wait leases and live claims across independently opened sessions.

use super::super::wait_registry::WaitTarget;
use super::super::BackendOwner;
use super::{table_error, ClaimIdentity, FileLockCoordinator};
use crate::row_locks::{LockTarget, ObservedLock};
use rusqlite::{Connection, OptionalExtension};
use std::collections::HashMap;

struct RelationTargets<'a> {
    connection: &'a Connection,
    by_generation: HashMap<u64, Option<LockTarget>>,
}

impl RelationTargets<'_> {
    fn target(&mut self, generation: u64) -> Result<Option<LockTarget>, String> {
        if let Some(target) = self.by_generation.get(&generation) {
            return Ok(target.clone());
        }
        let bytes = self
            .connection
            .prepare_cached("SELECT identity FROM identities WHERE generation=?1")
            .and_then(|mut query| {
                query
                    .query_row([generation.cast_signed()], |row| row.get::<_, Vec<u8>>(0))
                    .optional()
            })
            .map_err(|error| format!("read the relation identity of a lock: {error}"))?;
        let target = bytes.as_deref().and_then(LockTarget::relation);
        self.by_generation.insert(generation, target.clone());
        Ok(target)
    }
}

impl FileLockCoordinator {
    pub(in crate::row_locks) fn observed_locks(&self) -> Result<Vec<ObservedLock>, String> {
        let mut state = self.state.lock();
        let _metadata = self.wait_metadata()?;
        let backends = Self::backend_sessions(&state)?;
        let waits = self.observed_waits(&state)?;
        let lock = self.lock_row_claim_table(&mut state.rows)?;
        let mut result = Vec::new();
        let mut relations = Vec::new();
        lock.table()
            .scan(&mut |entry| {
                if !matches!(
                    entry.identity,
                    ClaimIdentity::RelationMode { .. } | ClaimIdentity::Transaction(_)
                ) {
                    return Ok(());
                }
                let Some(&pid) = backends.get(&BackendOwner {
                    process: entry.owner,
                    session: entry.session,
                }) else {
                    return Ok(());
                };
                if self.row_claim_owner_alive(&mut state.rows, entry.owner)? {
                    match entry.identity {
                        ClaimIdentity::Transaction(id) => {
                            result.push(ObservedLock::transaction(pid, id));
                        }
                        ClaimIdentity::RelationMode { generation, mode } => {
                            relations.push((pid, generation, mode, entry.fastpath, None));
                        }
                        _ => unreachable!("heavyweight claim"),
                    }
                }
                Ok(())
            })
            .map_err(|e| table_error("read heavyweight lock owners from", &e))?;
        drop(lock);
        for wait in waits {
            if let Some(&pid) = backends.get(&wait.owner) {
                match wait.target {
                    WaitTarget::Transaction(xid) => {
                        result.push(ObservedLock::transaction_wait(pid, xid, wait.started));
                    }
                    WaitTarget::Relation { generation, mode } => {
                        relations.push((pid, generation, mode, false, Some(wait.started)));
                    }
                }
            }
        }
        let mut targets = RelationTargets {
            connection: state.relation_identities.connection(),
            by_generation: HashMap::new(),
        };
        for (pid, generation, mode, fastpath, wait_started) in relations {
            if let Some(target) = targets.target(generation)? {
                result.push(ObservedLock::relation(
                    pid,
                    target,
                    mode,
                    fastpath,
                    wait_started,
                ));
            }
        }
        Ok(result)
    }
}
