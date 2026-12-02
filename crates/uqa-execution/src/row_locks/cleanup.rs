//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Release of session, savepoint-marked, and provisional lock ownership.

use super::{remove_inactive_versions, RowLockAcquisition, RowLockManager};

impl RowLockManager {
    pub fn release_mark_above(&self, session_id: u64, mark: u32) {
        let mut released_rows = Vec::new();
        let mut retained_identities = Vec::new();
        let mut released_relations = Vec::new();
        let mut state = self.state.lock();
        state.rows.retain(|key, grants| {
            grants.retain_mut(|grant| {
                if grant.session_id == session_id {
                    retained_identities.extend(grant.identity.clone());
                    grant.acquisitions.retain(|acquisition| {
                        let keep = acquisition.mark <= mark;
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
                        let keep = acquisition.mark <= mark;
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
        self.release_row_claims(session_id, &released_rows);
        drop(retained_identities);
        for (table, grant) in released_relations {
            self.release_relation_claims(session_id, table, grant.mode);
        }
        self.wake.notify_all();
    }

    pub fn release_session(&self, session_id: u64) {
        let mut released_rows = Vec::new();
        let mut retained_identities = Vec::new();
        let mut released_relations = Vec::new();
        let mut state = self.state.lock();
        state.rows.retain(|key, grants| {
            grants.retain(|grant| {
                if grant.session_id == session_id {
                    retained_identities.extend(grant.identity.clone());
                    for acquisition in &grant.acquisitions {
                        released_rows.push((*key, acquisition.strength));
                    }
                    return false;
                }
                true
            });
            !grants.is_empty()
        });
        state.relations.retain(|table, grants| {
            grants.retain(|grant| {
                if grant.session_id == session_id {
                    for acquisition in &grant.acquisitions {
                        released_relations.push((*table, *acquisition));
                    }
                    return false;
                }
                true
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
        self.release_row_claims(session_id, &released_rows);
        drop(retained_identities);
        for (table, grant) in released_relations {
            self.release_relation_claims(session_id, table, grant.mode);
        }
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
