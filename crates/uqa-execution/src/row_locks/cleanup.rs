//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Release of session, savepoint-marked, and provisional lock ownership.

use super::{remove_inactive_versions, RowLockAcquisition, RowLockManager};

impl RowLockManager {
    pub fn release_session(&self, session_id: u64) {
        self.release_locks(session_id, |_| false, true);
    }

    pub(super) fn release_detached(&self, session_id: u64) {
        self.release_locks(session_id, |_| false, false);
    }

    /// Release the top transaction without interrupting a command which still owns a session-level grant.
    pub fn release_transaction(&self, session_id: u64) {
        self.release_locks(session_id, |mark| mark.is_none(), true);
    }

    pub fn release_mark_above(&self, session_id: u64, mark: u32) {
        self.release_locks(
            session_id,
            |held| held.is_none_or(|current| current <= mark),
            true,
        );
    }

    fn release_locks(&self, session_id: u64, retain: impl Fn(Option<u32>) -> bool, native: bool) {
        let mut released_rows = Vec::new();
        let mut retained_identities = Vec::new();
        let mut released_relations = Vec::new();
        let mut state = self.state.lock();
        state.rows.retain(|key, grants| {
            grants.retain_mut(|grant| {
                if grant.session_id == session_id {
                    retained_identities.extend(grant.identity.clone());
                    grant.acquisitions.retain(|acquisition| {
                        let keep = retain(Some(acquisition.mark));
                        if !keep {
                            released_rows.push((*key, acquisition.strength));
                        }
                        keep
                    });
                }
                !grant.acquisitions.is_empty()
            });
            !grants.is_empty()
        });
        state.relations.retain(|table, grants| {
            grants.retain_mut(|grant| {
                if grant.session_id == session_id {
                    grant.acquisitions.retain(|acquisition| {
                        let keep = retain(acquisition.transaction_mark);
                        if !keep {
                            released_relations.push((*table, *acquisition));
                        }
                        keep
                    });
                }
                !grant.acquisitions.is_empty()
            });
            !grants.is_empty()
        });
        for &(table, grant) in &released_relations {
            state.release_fast_path(session_id, table, grant);
        }
        state.clear_row_wait(session_id);
        state.waiting_relations.remove_session(session_id);
        remove_inactive_versions(&mut state);
        drop(state);
        if native {
            self.release_row_claims(session_id, &released_rows);
            for (table, grant) in released_relations {
                self.release_relation_claims(session_id, table, grant.mode);
            }
        }
        drop(retained_identities);
        self.wake.notify_all();
    }

    pub fn rollback_acquisition(&self, acquisition: RowLockAcquisition) {
        let mut released = None;
        let mut retained_identity = None;
        let mut state = self.state.lock();
        let Some(grants) = state.rows.get_mut(&acquisition.key) else {
            return;
        };
        grants.retain_mut(|grant| {
            if grant.session_id == acquisition.session_id {
                retained_identity.clone_from(&grant.identity);
                grant.acquisitions.retain(|marked| {
                    let keep = marked.acquisition_id != acquisition.acquisition_id;
                    if !keep {
                        released = Some(marked.strength);
                    }
                    keep
                });
            }
            !grant.acquisitions.is_empty()
        });
        if grants.is_empty() {
            state.rows.remove(&acquisition.key);
        }
        remove_inactive_versions(&mut state);
        drop(state);
        if let Some(strength) = released {
            self.release_row_claims(acquisition.session_id, &[(acquisition.key, strength)]);
        }
        drop(retained_identity);
        self.wake.notify_all();
    }
}
