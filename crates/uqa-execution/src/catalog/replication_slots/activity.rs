//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Register endpoints under the slot publication lock. A slot claim belongs
//! to the live backend record and disappears when the backend goes away.

use super::{error, replication_role, CatalogContext, Snapshot};
use crate::catalog::activity::{
    wal::{Receiver, Sender, WALReceiverProgress, WALReceiverSource, WALSenderProgress},
    BackendConnection, ClientConnection,
};
use std::sync::Arc;
use uqa_core::LogSequenceNumber;
use uqa_sql::SQLError;

pub(super) fn slot_owners(
    context: &CatalogContext<'_>,
) -> Result<Vec<(LogSequenceNumber, i32)>, SQLError> {
    Ok(context
        .locks
        .backend_activity(None)?
        .iter()
        .filter_map(|row| {
            let BackendConnection::WALSender(sender) = &row.activity.status.connection else {
                return None;
            };
            sender.slot.map(|slot| (slot.creation, row.pid))
        })
        .collect())
}

fn register<T>(
    context: &CatalogContext<'_>,
    connection: impl FnOnce(&Snapshot<'_>) -> Result<BackendConnection, SQLError>,
    publish: impl FnOnce(BackendConnection) -> Result<T, SQLError>,
) -> Result<T, SQLError> {
    if !replication_role(context)? {
        return Err(error("42501", "permission denied to start replication"));
    }
    let snapshot = Snapshot::read(context)?;
    publish(connection(&snapshot)?)
}

pub fn register_sender<T>(
    context: &CatalogContext<'_>,
    client: ClientConnection,
    name: Option<&str>,
    publish: impl FnOnce(BackendConnection) -> Result<T, SQLError>,
) -> Result<T, SQLError> {
    register(
        context,
        |snapshot| {
            let slot = name
                .map(|name| {
                    let found = snapshot.acquire(name)?;
                    if let Some(pid) = found.temporary_owner {
                        return Err(error(
                            "55006",
                            format!("replication slot \"{name}\" is active for PID {pid}"),
                        ));
                    }
                    Ok(found.slot)
                })
                .transpose()?;
            Ok(BackendConnection::WALSender(Arc::new(Sender {
                client: Arc::new(client),
                progress: WALSenderProgress::default(),
                slot,
            })))
        },
        publish,
    )
}

pub fn register_receiver<T>(
    context: &CatalogContext<'_>,
    source: WALReceiverSource,
    publish: impl FnOnce(BackendConnection) -> Result<T, SQLError>,
) -> Result<T, SQLError> {
    register(
        context,
        |_| {
            if context.locks.backend_activity(None)?.iter().any(|row| {
                matches!(
                    row.activity.status.connection,
                    BackendConnection::WALReceiver(_)
                )
            }) {
                return Err(error("55006", "a WAL receiver is already active"));
            }
            Ok(BackendConnection::WALReceiver(Arc::new(Receiver {
                source: Arc::new(source),
                progress: WALReceiverProgress::default(),
            })))
        },
        publish,
    )
}
