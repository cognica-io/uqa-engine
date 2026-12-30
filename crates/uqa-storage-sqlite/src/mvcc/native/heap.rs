//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A native heap's version keys already contain its immutable storage generation.
//! Retiring a heap separates the name-based `SQLite` projection at the same boundary.

mod reclaim;
pub(in crate::mvcc) use reclaim::reclaim;
#[cfg(test)]
pub(in crate::mvcc::native) use reclaim::remove_history;

use super::{
    decode_record, invalid, owners, physical,
    NativeColumnType::{Blob, Text},
    NativeRecordFamily as Family, NativeRecordIdentity, NativeRecordLayout, NativeRecordOwner,
    NativeSnapshot,
};
use crate::{connection::Result, mvcc::PhysicalResult};
use rusqlite::{types::ValueRef, Connection};
use std::fmt::Write;
use uqa_core::memory::{Budgeted, MemoryError};
use uqa_storage::mvcc::VersionError;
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

    /// Tuple marks already carry the generation in their physical key. They
    /// share the lifetime of a heap without needing a projected table name.
    pub(super) fn heap_record(self) -> bool {
        self.heap_projection() || self == Self::TupleMarks
    }

    /// Keep the parent of each foreign key with the retired child rows.
    pub(crate) fn heap_projection(self) -> bool {
        self.heap_payload() || matches!(self, Self::BtreeIndexes | Self::OccurrenceFormats)
    }
}

impl NativeRecordIdentity {
    /// Tuple retirement evidence is stored as database metadata. Its logical
    /// owner is the heap generation encoded by the storage key.
    pub(super) fn retirement_owner(
        key: &[u8],
        control: &StorageReadControl,
    ) -> uqa_storage::mvcc::VersionResult<Option<NativeRecordOwner>> {
        let mut owner = None;
        Self::visit_key_components(key, control, |_, value| {
            if let ValueRef::Text(name) = value {
                owner = uqa_storage::mvcc::HeapRetirementKeys::table_for_key(name).map(|table| {
                    NativeRecordOwner::Object {
                        identity: table.object,
                        generation: table.generation,
                    }
                });
            }
            Ok(())
        })?;
        Ok(owner)
    }

    pub(super) fn retirement_marker(
        owner: NativeRecordOwner,
        control: &StorageReadControl,
    ) -> uqa_storage::mvcc::VersionResult<uqa_core::memory::BudgetedVec<u8>> {
        Self::new(Family::RetiredHeaps, owner)?.encode_key(&[], control)
    }

    /// The marker is the only record under this generation's complete key.
    /// Probe it on the same committed and private view as the proof.
    pub(crate) fn metadata_visible(
        read: &dyn uqa_storage::key_value::KeyValueRead,
        key: &[u8],
        control: &StorageReadControl,
    ) -> uqa_storage::StorageBackendResult<bool> {
        let Some(owner) =
            Self::retirement_owner(key, control).map_err(VersionError::into_storage_error)?
        else {
            return Ok(true);
        };
        let marker =
            Self::retirement_marker(owner, control).map_err(VersionError::into_storage_error)?;
        Ok(!read.contains_prefix_budgeted(&marker, control)?)
    }
}

fn proofs(owner: NativeRecordOwner) -> uqa_storage::mvcc::HeapRetirementKeys {
    let NativeRecordOwner::Object {
        identity,
        generation,
    } = owner
    else {
        unreachable!("a table heap has an object owner")
    };
    uqa_storage::mvcc::HeapRetirementKeys::for_table(
        uqa_storage::document_store::identifiers::DocumentIdNamespace {
            object: identity,
            generation,
        },
    )
}

fn proof_prefix(
    owner: NativeRecordOwner,
    database: uqa_storage::mvcc::DatabaseId,
    control: &StorageReadControl,
) -> uqa_storage::mvcc::VersionResult<uqa_core::memory::BudgetedVec<u8>> {
    NativeRecordIdentity::new(Family::Metadata, NativeRecordOwner::Database(database))?
        .encode_text_prefix(proofs(owner).prefix().as_bytes(), control)
}

impl NativeSnapshot {
    /// Only edits from this transaction need undo records. Committed keys stay
    /// where their readers expect them until the retained snapshot horizon moves.
    fn discard_private_rows(
        &self,
        batch: &mut dyn KeyValueBatch,
        owner: NativeRecordOwner,
        family: Family,
    ) -> Result<()> {
        let prefix = NativeRecordIdentity::new(family, owner)?.encode_prefix(&[], &self.control)?;
        self.discard_private_prefix(batch, &prefix)
    }

    fn discard_private_prefix(&self, batch: &mut dyn KeyValueBatch, prefix: &[u8]) -> Result<()> {
        if self.view.private_revision().is_none() {
            return Ok(());
        }
        let mut page =
            self.view
                .private_keys(prefix, None, super::session::RECORD_PAGE, &self.control)?;
        while let Some(last) = page.last() {
            for entry in page.iter() {
                batch.delete(entry.key())?;
            }
            page = self.view.private_keys(
                prefix,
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
        let prefix = proof_prefix(owner, self.database, &self.control)?;
        self.discard_private_prefix(batch, &prefix)?;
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
    // Spills are ordered by family. Seek directly to the marker range so
    // large unrelated commits need no additional traversal of their run.
    let prefix = NativeRecordIdentity::family_prefix(Family::RetiredHeaps, control)?;
    let mut writes = prepared
        .spilled_writes_from(&prefix)
        .unwrap_or_else(|| prepared.writes());
    while let Some(record) =
        writes.next_where(control, |metadata| Ok(metadata.key().starts_with(&prefix)))?
    {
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

// The separator and two hexadecimal identifiers follow the complete name.
// Standalone stores may use embedded NUL bytes in their names.
const ID_DIGITS: usize = 2 * size_of::<u128>();
const SUFFIX_BYTES: usize = 1 + 2 * ID_DIGITS;

pub(crate) fn revision_name(name: &str) -> String {
    let bytes = format!("CAST({name} AS BLOB)");
    let base = format!("CAST(substr({bytes}, 1, length({bytes}) - {SUFFIX_BYTES}) AS TEXT)");
    format!("CASE WHEN substr({bytes}, -{SUFFIX_BYTES}, 1) = x'00' AND EXISTS(SELECT 1 FROM _uqa_mvcc_native_retired_heaps WHERE name = {base}) AND NOT EXISTS(SELECT 1 FROM _uqa_mvcc_native_owners WHERE name = {name}) THEN {base} ELSE {name} END")
}

/// Until the original projection is retired its key remains the catalog name.
/// A later incarnation uses its immutable generation in a separate namespace.
/// Only the physical `SQLite` tables carry this address. The MVCC payload, image
/// and name binding continue to carry the SQL name.
pub(super) fn address(
    connection: &Connection,
    table: &str,
    owner: NativeRecordOwner,
    control: &StorageReadControl,
) -> PhysicalResult<Option<Budgeted<String>>> {
    let _bindings = physical::reserve_values(&[ValueRef::Text(table.as_bytes())], control)?;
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
    let bytes = table
        .len()
        .checked_add(SUFFIX_BYTES)
        .ok_or(VersionError::from(MemoryError::SizeOverflow))?;
    let allocation = control
        .memory()
        .reserve(bytes)
        .map_err(VersionError::from)?;
    let mut slot = String::with_capacity(bytes);
    slot.push_str(table);
    write!(
        slot,
        "\0{:0ID_DIGITS$x}{:0ID_DIGITS$x}",
        u128::from_be_bytes(identity),
        u128::from_be_bytes(generation)
    )
    .expect("write heap address");
    Ok(Some(Budgeted::new(slot, allocation)))
}

/// Catalog names and standalone names share the projection. A new binding
/// must not claim a physical address already used by another generation, in
/// either direction. Retained slots remain protected through reclamation.
pub(super) fn validate_binding(
    connection: &Connection,
    name: ValueRef<'_>,
    owner: NativeRecordOwner,
    control: &StorageReadControl,
) -> PhysicalResult<()> {
    let table = name.as_str().map_err(|_| invalid("invalid heap name"))?;
    if let Some(slot) = address(connection, table, owner, control)? {
        if owners::lookup(connection, ValueRef::Text(slot.as_bytes()), control)?.is_some() {
            return Err(invalid("native heap address overlaps a standalone name").into());
        }
    }
    check_slot(table, |base, addressed| {
        let parent = ValueRef::Text(base.as_bytes());
        Ok(
            owners::lookup(connection, parent, control)? == Some(addressed)
                || retired(connection, parent, addressed)?,
        )
    })
}

/// Check the reserved generation address at binding admission and again
/// against the final set of owners when publishing concurrent transactions.
fn check_slot<E: From<VersionError>>(
    table: &str,
    occupied: impl FnOnce(&str, NativeRecordOwner) -> std::result::Result<bool, E>,
) -> std::result::Result<(), E> {
    let Some((base, suffix)) = table.rsplit_once('\0') else {
        return Ok(());
    };
    if suffix.len() != SUFFIX_BYTES - 1
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Ok(());
    }
    let (object, generation) = suffix.split_at(ID_DIGITS);
    let addressed = NativeRecordOwner::Object {
        identity: u128::from_str_radix(object, 16)
            .expect("hexadecimal identity")
            .to_be_bytes(),
        generation: u128::from_str_radix(generation, 16)
            .expect("hexadecimal generation")
            .to_be_bytes(),
    };
    if occupied(base, addressed)? {
        return Err(invalid("standalone name overlaps a native heap address").into());
    }
    Ok(())
}

impl NativeSnapshot {
    pub(super) fn admit_heap_name(&self, name: ValueRef<'_>) -> Result<()> {
        let table = name.as_str().map_err(|_| invalid("invalid heap name"))?;
        check_slot(table, |base, owner| {
            if self.table_owner(base)? == Some(owner) {
                return Ok(true);
            }
            let mut collision = false;
            self.visit_rows(Family::RetiredHeaps, Some(owner), &[], |row| {
                collision = row[0] == ValueRef::Text(base.as_bytes());
                Ok(())
            })?;
            Ok(collision)
        })
    }
}

/// Share one address lookup across consecutive rows of a table.
#[derive(Default)]
pub(super) struct Addresses {
    last: Option<Projection>,
}

struct Projection {
    owner: NativeRecordOwner,
    name: Budgeted<Box<str>>,
    slot: Option<Budgeted<String>>,
}

impl Addresses {
    pub(super) fn project<'a>(
        &'a mut self,
        connection: &Connection,
        identity: NativeRecordIdentity,
        values: &mut [ValueRef<'a>],
        control: &StorageReadControl,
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
            .is_some_and(|entry| entry.owner == owner && &**entry.name == name)
        {
            let memory = control
                .memory()
                .reserve(name.len())
                .map_err(VersionError::from)?;
            self.last = Some(Projection {
                owner,
                name: Budgeted::new(name.into(), memory),
                slot: address(connection, name, owner, control)?,
            });
        }
        if let Some(slot) = self.last.as_ref().and_then(|entry| entry.slot.as_ref()) {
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
        let projected = self.project(connection, identity, values, control)?;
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
