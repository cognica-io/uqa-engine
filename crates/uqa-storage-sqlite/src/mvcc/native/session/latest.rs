//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical reads of native SQL rows and indexes at their retained logical revision.
//!
//! A record commit updates SQL projections and their revision in one physical transaction. Tuple headers and `MultiXact` members are observed independently. Callers read SQL rows, indexes or graph data here and merge their private changes where applicable.

use rusqlite::{types::ValueRef, Connection};
use uqa_core::memory::BudgetedVec;
use uqa_storage::mvcc::VersionResult;
use uqa_storage::read_control::StorageReadControl;

use super::latest_documents::stores_alone;
use super::{Family, NativeRecordIdentity, NativeRecordOwner, NativeSnapshot};
use crate::catalog::TABLE_DATA_SCOPE;
use crate::connection::Result;
use crate::mvcc::codec;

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
        self.read_committed_projection(None, control, read)
    }

    pub(crate) fn data_revision_key(
        &self,
        table: &str,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        NativeRecordIdentity::new(
            Family::CacheRevisions,
            NativeRecordOwner::Database(self.database),
        )?
        .encode_key(
            &[
                ValueRef::Text(TABLE_DATA_SCOPE.as_bytes()),
                ValueRef::Text(table.as_bytes()),
            ],
            control,
        )
    }

    /// A table's document and posting changes publish its data revision in the
    /// same commit. Statistics have their own revision. The caller merges the
    /// session's private records with these committed rows.
    pub(crate) fn read_table_projection<T>(
        &self,
        table: &str,
        owner: NativeRecordOwner,
        control: &StorageReadControl,
        read: &mut dyn FnMut(&Connection, &str) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        self.read_committed_projection(Some(table), control, &mut |connection| {
            if !stores_alone(connection, table, owner, control)? {
                return Ok(None);
            }
            let slot = super::super::heap::address(connection, table, owner, control)
                .map_err(crate::mvcc::Error::into_version)?;
            read(connection, slot.as_deref().map_or(table, String::as_str))
        })
    }

    fn read_committed_projection<T>(
        &self,
        table: Option<&str>,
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
        let result = snapshot.read_latest_sql_projection(
            control,
            |connection, boundary| {
                let Some(table) = table else {
                    return Ok(false);
                };
                let key = self.data_revision_key(table, control)?;
                let _bindings = crate::read_control::reserve_bindings(control, &[&key])?;
                Ok(codec::head(connection, &key)?.is_some_and(|head| head <= boundary))
            },
            |connection| Ok(read(connection)?),
        )?;
        self.control.check()?;
        control.check()?;
        Ok(result)
    }
}
