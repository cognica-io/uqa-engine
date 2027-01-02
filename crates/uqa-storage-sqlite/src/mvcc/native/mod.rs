//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native `SQLite` row mapping, atomic baseline conversion and evaluated commit materialization. The record adapter preserves existing physical tables while shared storage owns private changes and visibility; native catalog/store session routing remains separate.

mod backup;
mod capture;
pub use backup::SQLiteNativeBackupImage;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub use backup::{SQLiteNativeBackupImport, SQLiteNativeImageImportReader};
mod diskann;
mod document_fields;
pub(crate) use document_fields::DocumentInput;
pub(crate) use row::{binary_pair_limit, variable_fields_limit, vector_row_limit};
mod family;
mod field_guards;
pub(crate) use field_guards::VECTOR_FIELD_GUARD_PREFIX;
pub(crate) mod foreign_servers;
mod format;
mod graph_cache;
mod graph_guards;
mod graph_lifetimes;
mod graph_lookup;
pub(super) mod heap;
pub(crate) use heap::revision_name as heap_revision_name;
mod key;
mod layout;
mod maintenance;
mod notifications;
pub(super) use maintenance::NativeMaintenanceRecords;
mod model_records;
mod vector_sums;
pub(super) use model_records::NativeModelCounters;
pub(crate) use vector_sums::parts as vector_sum_parts;
pub(super) use vector_sums::NativeVectorSums;
mod multixact;
mod occurrence_guards;
mod owners;
mod physical;
pub(crate) mod populations;
pub(crate) mod private_btree;
mod projection;
mod queue;
mod row;
mod sequence_values;
mod sequences;
mod session;
mod standalone_graph;
mod tuple_marks;
pub(super) use tuple_marks::NativeTupleMarkRecords;
mod vector_guards;

pub(crate) use session::{NativeSnapshot, PrivateRows};

pub(super) use capture::{capture_key, CapturedKey};
#[cfg(test)]
pub(super) use format::CURRENT_VERSION;
pub(super) use format::{
    check_mapping, initialize, initialize_from_catalog, initialize_in, present, reject_mapped,
};
pub(super) use format::{initialize_restoration, validate_restoration};
pub(super) use projection::materialize;

#[cfg(test)]
mod tests;

pub use family::NativeRecordFamily;
pub use key::{NativeRecordIdentity, NativeRecordOwner};
pub(crate) use layout::document_row;
pub use layout::{NativeColumnType, NativeRecordLayout};
pub use row::{decode_row, encode_row};

#[cfg(test)]
fn remove_later_provider_tables(
    connection: &rusqlite::Connection,
    version: u32,
) -> rusqlite::Result<()> {
    for &(_, family, _) in format::PROVIDER_TABLES
        .iter()
        .filter(|(introduced, _, _)| *introduced > version)
        .rev()
    {
        if family == NativeRecordFamily::RetiredHeaps {
            format::previous_heap_revisions(connection)?;
        }
        let table = family.layout().table;
        assert_eq!(
            connection.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row
                .get::<_, i64>(0))?,
            0
        );
        connection.execute_batch(&format!("DROP TABLE {table}"))?;
    }
    Ok(())
}

/// Construct the predecessor schema without tuple marks or the later document header columns.
#[cfg(test)]
pub(super) fn use_original_tuple_schema(connection: &rusqlite::Connection) -> rusqlite::Result<()> {
    remove_later_provider_tables(connection, format::TUPLE_MARK_VERSION - 1)?;
    let layout = NativeRecordFamily::Documents.layout();
    for column in layout.columns[NativeRecordLayout::ORIGINAL_DOCUMENT_COLUMNS..]
        .iter()
        .rev()
    {
        connection.execute_batch(&format!(
            "ALTER TABLE {} DROP COLUMN {column}",
            layout.table
        ))?;
    }
    Ok(())
}

use rusqlite::types::ValueRef;
use uqa_core::memory::BudgetedVec;
use uqa_storage::mvcc::{CommitSequence, DatabaseId, RecordWrite, VersionError, VersionResult};
use uqa_storage::read_control::StorageReadControl;

/// Stable data addressing, independent of the transaction history incarnation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct NativeRecordNamespace(pub(super) DatabaseId);

pub(super) struct NativeMapping {
    pub(super) identity: DatabaseId,
    pub(super) namespace: NativeRecordNamespace,
}

/// One evaluated native row in the provider's record encoding. Its charged buffers can be borrowed by common storage's conditional commit preparation.
#[derive(Debug)]
pub struct NativeRecord {
    key: BudgetedVec<u8>,
    row: BudgetedVec<u8>,
}

impl NativeRecord {
    pub fn encode(
        family: NativeRecordFamily,
        owner: NativeRecordOwner,
        values: &[ValueRef<'_>],
        control: &StorageReadControl,
    ) -> VersionResult<Self> {
        control.cancellation().check()?;
        let layout = family.layout();
        let identity = NativeRecordIdentity::new(family, owner)?;
        let mut expanded = [ValueRef::Null; layout::DOCUMENT_COLUMNS.len()];
        let values = if family == NativeRecordFamily::Documents
            && (NativeRecordLayout::ORIGINAL_DOCUMENT_COLUMNS..expanded.len())
                .contains(&values.len())
        {
            expanded[..values.len()].copy_from_slice(values);
            &expanded[..]
        } else {
            values
        };
        identity.validate_row(values, control)?;
        let mut components = BudgetedVec::new(control.memory());
        for &column in layout.identity_columns {
            components.push(values[column])?;
        }
        let key = identity.encode_key(&components, control)?;
        let row = layout.encode_values(values, control)?;
        Ok(Self { key, row })
    }

    pub fn key(&self) -> &[u8] {
        &self.key
    }

    pub fn row(&self) -> &[u8] {
        &self.row
    }

    pub fn write(&self, expected: Option<CommitSequence>) -> RecordWrite<'_> {
        RecordWrite {
            key: self.key(),
            expected,
            value: Some(self.row()),
        }
    }
}

/// Validate a retained row against its full native key and return borrowed column values. This rejects a correct-looking payload addressed to a different tuple or family before physical materialization.
pub fn decode_record<'a>(
    key: &[u8],
    row: &'a [u8],
    control: &StorageReadControl,
) -> VersionResult<(NativeRecordIdentity, BudgetedVec<ValueRef<'a>>)> {
    control.cancellation().check()?;
    let identity = NativeRecordIdentity::decode(key)?;
    let layout = identity.family().layout();
    let values = layout.decode_values(row, control)?;
    identity.validate_row(&values, control)?;
    if !identity.matches_row_key(key, &values, control)? {
        return Err(invalid("native row does not match its record key"));
    }
    Ok((identity, values))
}

fn invalid(message: &'static str) -> VersionError {
    VersionError::InvalidEncoding(message)
}
