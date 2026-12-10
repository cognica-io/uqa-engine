//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical reads of native SQL rows and indexes at their retained logical revision.
//!
//! A record commit updates SQL projections and their revision in one physical transaction. Tuple headers and `MultiXact` members are observed independently. Callers read SQL rows, indexes or graph data here and merge their private changes where applicable.

use rusqlite::Connection;
use uqa_storage::read_control::StorageReadControl;

use super::NativeSnapshot;
use crate::connection::Result;

impl NativeSnapshot {
    /// Run `read` in one physical read when the SQL projection holds this snapshot's rows. Otherwise the caller receives `None` and reads the records. The callback uses the supplied connection.
    pub(crate) fn read_latest_projection<T>(
        &self,
        control: &StorageReadControl,
        read: &mut dyn FnMut(&Connection) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        self.control.check()?;
        control.check()?;
        if self.view.private_revision().is_some() {
            return Ok(None);
        }
        self.read_latest_committed(control, read)
    }

    /// Read the current SQL rows and indexes when they match this snapshot's committed data. The callback merges any relevant private records. A newer SQL commit yields `None`.
    pub(super) fn read_latest_committed<T>(
        &self,
        control: &StorageReadControl,
        read: &mut dyn FnMut(&Connection) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let Some(snapshot) = self
            .view
            .committed()
            .provider_snapshot()
            .and_then(|snapshot| snapshot.downcast_ref::<crate::mvcc::read::Snapshot>())
        else {
            return Ok(None);
        };
        let result =
            snapshot.read_latest_sql_projection(control, |connection| Ok(read(connection)?))?;
        self.control.check()?;
        control.check()?;
        Ok(result)
    }
}
