//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog text reads use the connection's record representation and retain the caller's memory allowance.

use super::{string_ref, text, Catalog, Family, NativeRecordOwner, NativeSnapshot};
use crate::mvcc::native::{decode_record, NativeRecordIdentity};
use crate::read_control::{payload_length, read_snapshot, reserve_bindings};
use rusqlite::types::ValueRef;
use rusqlite::OptionalExtension;
use uqa_core::memory::{Budgeted, BudgetedString};
use uqa_storage::{
    catalog::input::CatalogRecords,
    catalog::text_input::{
        CatalogTextDecoder, CatalogTextFamily, CatalogTextInput, CatalogTextLimits, CatalogTextRow,
    },
    catalog::text_load::{CatalogTextLoad, CatalogTextOrder},
    key_value::KeyValueRead,
    read_control::StorageReadControl,
    StorageBackendError, StorageBackendResult,
};

impl NativeSnapshot {
    pub(in crate::catalog) fn metadata_records(
        &self,
        name_prefix: &str,
        limits: CatalogTextLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<CatalogRecords> {
        self.control.check()?;
        control.check()?;
        limits.validate()?;
        control.check_value_size(name_prefix.len(), limits.maximum_key_bytes)?;
        let prefix =
            NativeRecordIdentity::new(Family::Metadata, NativeRecordOwner::Database(self.database))
                .and_then(|identity| identity.encode_text_prefix(name_prefix.as_bytes(), control))
                .map_err(uqa_storage::mvcc::VersionError::into_storage_error)?;
        let markers = NativeRecordIdentity::family_prefix(Family::RetiredHeaps, control)
            .map_err(uqa_storage::mvcc::VersionError::into_storage_error)?;
        let read = self.record_read().retain(&[&prefix, &markers])?;
        CatalogRecords::new_snapshot_filtered(
            read,
            &prefix,
            NativeRecordIdentity::metadata_visible,
            limits,
            control,
        )
    }
}

impl Catalog {
    pub(in crate::catalog) fn native_metadata_input(
        &self,
        name_prefix: &str,
        limits: CatalogTextLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<CatalogTextInput> {
        control.check()?;
        let snapshot = self.conn.native_snapshot()?.ok_or_else(|| {
            StorageBackendError::Other("retained catalog input requires native records".into())
        })?;
        snapshot
            .metadata_records(name_prefix, limits, control)?
            .rows(decode)
    }

    pub(in crate::catalog) fn text_point_with_control(
        &self,
        family: Family,
        version: uqa_storage::key_value::RecordReadVersion,
        name: &str,
        limits: CatalogTextLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<Budgeted<String>>> {
        control.check()?;
        limits.validate()?;
        control.check_value_size(name.len(), limits.maximum_key_bytes)?;
        let Some(snapshot) = self.conn.native_snapshot()? else {
            if version == uqa_storage::key_value::RecordReadVersion::FirstSuccessor {
                return Err(StorageBackendError::Other(
                    "metadata history requires native records".into(),
                ));
            }
            return Ok(self.conn.with(|connection| {
                read_snapshot(connection, |connection| {
                    read_serialized_text(connection, family, name, limits, control)
                })
            })?);
        };
        let identity =
            NativeRecordIdentity::new(family, NativeRecordOwner::Database(snapshot.database))
                .map_err(uqa_storage::mvcc::VersionError::into_storage_error)?;
        let key = identity
            .encode_key(&[text(name)], control)
            .map_err(uqa_storage::mvcc::VersionError::into_storage_error)?;
        control.check_value_size(key.len(), limits.maximum_key_bytes)?;
        let read = snapshot.record_read();
        if family == Family::Metadata
            && !NativeRecordIdentity::metadata_visible(&read, &key, control)?
        {
            return Ok(None);
        }
        let mut result = None;
        version.visit_bounded(
            &read,
            &key,
            limits.maximum_value_bytes,
            control,
            &mut |value| {
                if let Some(value) = value {
                    let (_, row) = decode_record(&key, value, control)
                        .map_err(uqa_storage::mvcc::VersionError::into_storage_error)?;
                    result = Some(retain_text(row[1], control)?);
                }
                Ok(())
            },
        )?;
        control.check()?;
        read.control().check()?;
        Ok(result)
    }

    pub(in crate::catalog) fn native_text_load(
        &self,
        family: CatalogTextFamily,
        limits: CatalogTextLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<CatalogTextLoad> {
        CatalogTextLoad::new(
            self.native_text_input(family, limits, control)?,
            CatalogTextOrder::Physical,
            control,
        )
    }

    pub(in crate::catalog) fn native_text_input(
        &self,
        family: CatalogTextFamily,
        limits: CatalogTextLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<CatalogTextInput> {
        let (family, decoder): (_, CatalogTextDecoder) = match family {
            CatalogTextFamily::Metadata => return self.native_metadata_input("", limits, control),
            CatalogTextFamily::Models => (Family::Models, decode),
            CatalogTextFamily::ScoringParameters => (Family::ScoringParams, decode),
            CatalogTextFamily::Analyzers => (Family::Analyzers, decode),
            CatalogTextFamily::AnalyzerDescriptors => (Family::Analyzers, decode_descriptor),
            CatalogTextFamily::PathIndexes => (Family::PathIndexes, decode),
        };
        self.native_row_input(family, decoder, limits, control)
    }
}

fn read_serialized_text(
    connection: &rusqlite::Connection,
    family: Family,
    name: &str,
    limits: CatalogTextLimits,
    control: &StorageReadControl,
) -> crate::Result<Option<Budgeted<String>>> {
    let layout = family.layout();
    let key = layout.columns[layout.primary_key[0]];
    let value = layout.columns[1];
    let source = format!("FROM {} WHERE {key} = ?1", layout.table);
    let _binding = reserve_bindings(control, &[name.as_bytes()])?;
    let size: Option<i64> = connection
        .query_row(
            &format!("SELECT octet_length({value}) {source}"),
            [name],
            |row| row.get(0),
        )
        .optional()?;
    let Some(size) = size else { return Ok(None) };
    let size = payload_length(size)?;
    control.check_value_size(size, limits.maximum_value_bytes)?;
    let _provider_buffer = control.memory().reserve(size)?;
    let mut statement = connection.prepare_cached(&format!("SELECT {value} {source}"))?;
    let mut rows = statement.query([name])?;
    let row = rows.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    let text = retain_text(row.get_ref(0)?, control)?;
    Ok(Some(text))
}

fn retain_text(
    value: ValueRef<'_>,
    control: &StorageReadControl,
) -> crate::Result<Budgeted<String>> {
    control.check()?;
    let mut owned = BudgetedString::new(control.memory());
    owned.push_str(string_ref(value)?)?;
    control.check()?;
    let (text, memory) = owned.into_parts();
    Ok(Budgeted::new(text, memory))
}

fn decode(
    key: &[u8],
    value: &[u8],
    control: &StorageReadControl,
) -> StorageBackendResult<Option<Budgeted<CatalogTextRow>>> {
    decode_column(key, value, control, 1, false)
}

fn decode_descriptor(
    key: &[u8],
    value: &[u8],
    control: &StorageReadControl,
) -> StorageBackendResult<Option<Budgeted<CatalogTextRow>>> {
    decode_column(key, value, control, 2, true)
}

fn decode_column(
    key: &[u8],
    value: &[u8],
    control: &StorageReadControl,
    column: usize,
    nonnull: bool,
) -> StorageBackendResult<Option<Budgeted<CatalogTextRow>>> {
    let (_, row) = decode_record(key, value, control)
        .map_err(uqa_storage::mvcc::VersionError::into_storage_error)?;
    if nonnull && row[column] == ValueRef::Null {
        return Ok(None);
    }
    CatalogTextRow::copy(string_ref(row[0])?, string_ref(row[column])?, control).map(Some)
}
