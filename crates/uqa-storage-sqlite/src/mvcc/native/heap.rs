//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A native heap's version keys already contain its immutable storage generation.
//! Retiring a heap separates the name-based SQLite projection at the same boundary.

mod reclaim;
pub(in crate::mvcc) use reclaim::reclaim;

use super::{
    decode_record, invalid, owners, physical,
    NativeColumnType::{Blob, Text},
    NativeRecordFamily as Family, NativeRecordIdentity, NativeRecordLayout, NativeRecordOwner,
    NativeSnapshot,
};
use crate::{connection::Result, mvcc::PhysicalResult};
use rusqlite::{types::ValueRef, Connection};
use uqa_storage::{mvcc::PreparedRecordCommit, read_control::StorageReadControl, KeyValueBatch};

pub(super) const SQL: &str = "CREATE TABLE _uqa_mvcc_native_retired_heaps (name TEXT NOT NULL, object_id BLOB NOT NULL, storage_generation BLOB NOT NULL, PRIMARY KEY(name, object_id, storage_generation)) WITHOUT ROWID";

pub(super) const LAYOUT: NativeRecordLayout = NativeRecordLayout {
    family: Family::RetiredHeaps,
    table: "_uqa_mvcc_native_retired_heaps",
    columns: &["name", "object_id", "storage_generation"],
    column_types: &[Text, Blob, Blob],
    nullable: &[false; 3],
    primary_key: &[0, 1, 2],
    identity_columns: &[],
    object_owned: true,
};

impl Family {
    /// Rows which never survive heap replacement. Index and analyzer declarations
    /// are copied independently of their entries.
    pub(crate) fn heap_payload(self) -> bool {
        matches!(
            self,
            Self::Documents
                | Self::DocumentBlobs
                | Self::BtreeIndexEntries
                | Self::BtreeIndexRepairs
                | Self::DocLengths
                | Self::FieldStats
                | Self::PostingClusters
                | Self::PostingDocuments
                | Self::OccurrenceClusters
                | Self::OccurrenceDocuments
                | Self::OccurrenceFields
                | Self::OccurrenceLengths
                | Self::OccurrenceSkips
                | Self::OccurrenceBlockMax
                | Self::OccurrenceGuards
        )
    }

    /// Keep the parent of each foreign key with the retired child rows.
    pub(crate) fn heap_projection(self) -> bool {
        self.heap_payload() || matches!(self, Self::BtreeIndexes | Self::OccurrenceFormats)
    }
}

impl NativeSnapshot {
    /// Only edits from this transaction need undo records. Committed keys stay
    /// where their readers expect them until the retained snapshot horizon moves.
    pub(crate) fn discard_private_rows(
        &self,
        batch: &mut dyn KeyValueBatch,
        owner: NativeRecordOwner,
        family: Family,
    ) -> Result<()> {
        if self.view.private_revision().is_none() {
            return Ok(());
        }
        let prefix = NativeRecordIdentity::new(family, owner)?.encode_prefix(&[], &self.control)?;
        let mut page =
            self.view
                .private_keys(&prefix, None, super::session::RECORD_PAGE, &self.control)?;
        while let Some(last) = page.last() {
            for entry in page.iter() {
                batch.delete(entry.key())?;
            }
            page = self.view.private_keys(
                &prefix,
                Some(last.key()),
                super::session::RECORD_PAGE,
                &self.control,
            )?;
        }
        Ok(())
    }

    pub(crate) fn retire_heap(
        &self,
        batch: &mut dyn KeyValueBatch,
        owner: NativeRecordOwner,
    ) -> Result<()> {
        let NativeRecordOwner::Object {
            identity,
            generation,
        } = owner
        else {
            return Err(invalid("a native heap requires a table owner").into());
        };
        // A rename in this transaction may already have changed the name. The
        // address to detach is the one in the committed definition.
        let key =
            NativeRecordIdentity::new(Family::Tables, owner)?.encode_key(&[], &self.control)?;
        let definition = self.view.committed().get(&key, &self.control)?;
        if let Some(row) = definition.as_ref().and_then(|record| record.value()) {
            let (_, values) = decode_record(&key, row, &self.control)?;
            let name = owners::canonical_name(&values, &self.control)
                .map_err(crate::mvcc::Error::into_version)?;
            self.put_row(
                batch,
                Family::RetiredHeaps,
                owner,
                &[
                    ValueRef::Text(&name),
                    ValueRef::Blob(&identity),
                    ValueRef::Blob(&generation),
                ],
            )?;
        }
        for family in Family::all().filter(|f| f.heap_payload()) {
            self.discard_private_rows(batch, owner, family)?;
        }
        Ok(())
    }
}

/// Install retirement records inside the materialization transaction before
/// selecting the new physical keys. Only the current committed owner can detach
/// its storage. Publication also checks that it actually relinquished the name.
pub(super) fn prepare(
    connection: &Connection,
    prepared: &PreparedRecordCommit,
    control: &StorageReadControl,
) -> PhysicalResult<bool> {
    let mut any = false;
    let mut writes = prepared.writes();
    while let Some(record) = writes.next_where(control, |metadata| {
        Ok(NativeRecordIdentity::decode(metadata.key())?.family() == Family::RetiredHeaps)
    })? {
        let row = record
            .value()
            .ok_or_else(|| invalid("native heap retirement is immutable"))?;
        let (identity, values) = decode_record(record.key(), row, control)?;
        if record.expected().is_some()
            || owners::lookup(connection, values[0], control)? != Some(identity.owner())
        {
            return Err(invalid("only an active native table can retire its heap").into());
        }
        physical::upsert(connection, &LAYOUT, &values, control)?;
        any = true;
    }
    Ok(any)
}

pub(super) fn retired(
    connection: &Connection,
    name: ValueRef<'_>,
    owner: NativeRecordOwner,
) -> PhysicalResult<bool> {
    let NativeRecordOwner::Object {
        identity,
        generation,
    } = owner
    else {
        return Err(invalid("retirement requires an object owner").into());
    };
    Ok(connection.prepare_cached("SELECT EXISTS(SELECT 1 FROM _uqa_mvcc_native_retired_heaps WHERE name = ?1 AND object_id = ?2 AND storage_generation = ?3)")?
        .query_row(rusqlite::params![rusqlite::types::ToSqlOutput::Borrowed(name), identity, generation], |row| row.get(0))?)
}

/// Until the original projection is retired its key remains the catalog name.
/// A later incarnation uses its immutable generation in a separate namespace.
/// Only the physical SQLite tables carry this address. The MVCC payload, image
/// and name binding continue to carry the SQL name.
pub(super) fn address(
    connection: &Connection,
    table: &str,
    owner: NativeRecordOwner,
) -> PhysicalResult<Option<String>> {
    let separated: bool = connection
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM _uqa_mvcc_native_retired_heaps WHERE name = ?1)",
        )?
        .query_row([table], |row| row.get(0))?;
    if !separated {
        return Ok(None);
    }
    let NativeRecordOwner::Object {
        identity,
        generation,
    } = owner
    else {
        return Err(invalid("heap address requires an object owner").into());
    };
    Ok(Some(format!(
        "{table}\0{:032x}{:032x}",
        u128::from_be_bytes(identity),
        u128::from_be_bytes(generation)
    )))
}

/// Share one address lookup across consecutive rows of a table.
#[derive(Default)]
pub(super) struct Addresses {
    last: Option<(NativeRecordOwner, Box<str>, Option<String>)>,
}

impl Addresses {
    pub(super) fn project<'a>(
        &'a mut self,
        connection: &Connection,
        identity: NativeRecordIdentity,
        values: &mut [ValueRef<'a>],
    ) -> PhysicalResult<bool> {
        if !identity.family().heap_projection() {
            return Ok(false);
        }
        let name = values[0]
            .as_str()
            .map_err(|_| invalid("heap name is not text"))?;
        let owner = identity.owner();
        if !self
            .last
            .as_ref()
            .is_some_and(|(o, n, _)| *o == owner && &**n == name)
        {
            self.last = Some((owner, name.into(), address(connection, name, owner)?));
        }
        if let Some((_, _, Some(slot))) = &self.last {
            values[0] = ValueRef::Text(slot.as_bytes());
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn validate<'a>(
        &'a mut self,
        connection: &Connection,
        identity: NativeRecordIdentity,
        values: &mut [ValueRef<'a>],
        row: &[u8],
        control: &StorageReadControl,
    ) -> PhysicalResult<uqa_core::memory::BudgetedVec<u8>> {
        let layout = identity.family().layout();
        let projected = self.project(connection, identity, values)?;
        let key = physical::physical_key(layout, values, control)?;
        let encoded = projected
            .then(|| layout.encode_values(values, control))
            .transpose()?;
        let expected = encoded.as_deref().unwrap_or(row);
        if physical::get(connection, layout, &key, control)?.as_deref() != Some(expected) {
            return Err(invalid("native materialization disagrees with its record history").into());
        }
        Ok(key)
    }
}
