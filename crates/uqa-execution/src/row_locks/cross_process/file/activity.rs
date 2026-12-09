//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Remote session status uses the same protected database and live process identity as lock ownership.

use super::{BackendOwner, FileLockCoordinator};
use crate::catalog::activity::BackendActivity;
use crate::row_locks::activity_publication::{BackendIdentity, PublishedStatus, StatusField};
use rusqlite::{params, OptionalExtension};
use uqa_sql::catalog::wait_events::BackendWait;

fn status_error(error: impl std::fmt::Display) -> String {
    format!("access shared backend activity: {error}")
}

impl FileLockCoordinator {
    pub(in crate::row_locks) fn store_backend_activity(
        &self,
        number: u32,
        session: u64,
        field: StatusField,
        status: &PublishedStatus,
    ) -> Result<(), String> {
        let encode_wait = || {
            status
                .wait
                .map(|event| serde_json::to_string(&event))
                .transpose()
                .map_err(status_error)
        };
        let state = self.state.lock();
        let conn = state.relation_identities.connection();
        let encode_progress = || {
            status
                .progress
                .as_ref()
                .map(serde_json::to_vec)
                .transpose()
                .map_err(status_error)
        };
        // The publisher retires under its own mutex before the registration can be reused.
        let changed = match field {
            StatusField::Command => {
                let wait = encode_wait()?;
                let progress = encode_progress()?;
                conn.prepare_cached(
                    "INSERT INTO lock_backend_activity(backend_number,command,application,wait,xmin,progress)
                     SELECT backend_number,?1,?2,?3,?4,?8 FROM lock_backends WHERE backend_number=?5 AND native_pid=?6 AND session=?7
                     ON CONFLICT(backend_number) DO UPDATE SET command=excluded.command,application=excluded.application,wait=excluded.wait,xmin=excluded.xmin,progress=excluded.progress"
                ).and_then(|mut stmt| stmt.execute(params![status.command.as_deref(), status.application.as_ref(),
                      wait, status.xmin,number,std::process::id(),session.cast_signed(), progress]))
            }
            StatusField::Application => conn.prepare_cached("UPDATE lock_backend_activity SET application=?2 WHERE backend_number=?1")
                .and_then(|mut stmt|stmt.execute(params![number,status.application.as_ref()])),
            StatusField::Wait => {
                let wait = encode_wait()?;
                conn.prepare_cached("UPDATE lock_backend_activity SET wait=?2 WHERE backend_number=?1")
                    .and_then(|mut stmt|stmt.execute(params![number,wait]))
            }
            StatusField::Horizon => conn.prepare_cached("UPDATE lock_backend_activity SET xmin=?2 WHERE backend_number=?1")
                .and_then(|mut stmt|stmt.execute(params![number,status.xmin])),
            StatusField::Progress => {
                let progress = encode_progress()?;
                conn.prepare_cached("UPDATE lock_backend_activity SET progress=?2 WHERE backend_number=?1")
                    .and_then(|mut stmt|stmt.execute(params![number,progress]))
            }
        }.map_err(status_error)?;
        if changed == 0 {
            return Err("backend activity registration has ended".into());
        }
        Ok(())
    }

    pub(in crate::row_locks) fn remote_backend_activity(
        &self,
    ) -> Result<Vec<(BackendIdentity, i32, BackendActivity)>, String> {
        let mut state = self.state.lock();
        let records = {
            let mut query = state.relation_identities.connection().prepare_cached(
                "SELECT b.backend_number,b.owner_slot,b.owner_generation,b.session,b.pid,a.command,a.application,a.xmin,x.xid,a.progress
                 FROM lock_backends b JOIN lock_backend_activity a USING(backend_number)
                 LEFT JOIN lock_backend_xids x USING(backend_number) WHERE b.native_pid<>?1"
            ).map_err(status_error)?;
            let rows = query
                .query_map([std::process::id()], |row| {
                    let key = BackendIdentity {
                        number: row.get(0)?,
                        owner: BackendOwner::from_row(row)?,
                    };
                    Ok((
                        key,
                        row.get::<_, i32>(4)?,
                        row.get::<_, Vec<u8>>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, Option<u32>>(7)?,
                        row.get::<_, Option<u32>>(8)?,
                        row.get::<_, Option<Vec<u8>>>(9)?,
                    ))
                })
                .map_err(status_error)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(status_error)?
        };
        let mut result = Vec::with_capacity(records.len());
        for (key, pid, bytes, application, xmin, xid, progress) in records {
            let Some(backend) = self.published_backend_xid(&mut state.rows, key, xid)? else {
                continue;
            };
            let mut status: crate::catalog::activity::BackendStatus =
                serde_json::from_slice(&bytes).map_err(status_error)?;
            status.command.progress = progress
                .as_deref()
                .map(serde_json::from_slice)
                .transpose()
                .map_err(status_error)?;
            let activity = BackendActivity {
                status,
                application_name: application.into(),
                transaction_id: backend.xid,
                snapshot_xmin: xmin,
            };
            result.push((key, pid, activity));
        }
        Ok(result)
    }

    pub(in crate::row_locks) fn remote_backend_wait(
        &self,
        backend: BackendIdentity,
        lock_wait: Option<BackendWait>,
    ) -> Result<Option<BackendWait>, String> {
        let mut state = self.state.lock();
        let wait = state.relation_identities.connection().prepare_cached(
            "SELECT a.wait FROM lock_backend_activity a JOIN lock_backends b USING(backend_number)
             WHERE b.backend_number=?1 AND b.owner_slot=?2 AND b.owner_generation=?3 AND b.session=?4"
        ).and_then(|mut query| {
            let owner = backend.owner;
            query.query_row(
                params![backend.number, owner.process.slot, owner.process.generation, owner.session.cast_signed()],
                |row| row.get::<_, Option<String>>(0),
            ).optional()
        }).map_err(status_error)?;
        let Some(wait) = wait else { return Ok(None) };
        if self
            .published_backend_xid(&mut state.rows, backend, None)?
            .is_none()
        {
            return Ok(None);
        }
        Ok(wait
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(status_error)?
            .or(lock_wait))
    }
}
