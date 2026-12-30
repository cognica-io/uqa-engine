//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Rebuild in dependency order, then compare every physical row with its staged immutable record.

use super::{
    decode_record, invalid, owners, physical, publish_row, read, BudgetedVec, CommitSequence,
    Connection, DatabaseId, Error, Family, NativeRecord, NativeRecordIdentity, NativeRecordOwner,
    PhysicalResult, StorageReadControl, VersionError, ORDER,
};
use crate::mvcc::backup_import::{physical_error, sqlite_error, ImageWriter};
use uqa_storage::backup::{BackupResult, RecordImageImportProgress};

enum Stage {
    Publish,
    Verify,
    Complete,
}

pub(in crate::mvcc::native) struct ImageProjection {
    namespace: DatabaseId,
    sequence: CommitSequence,
    cursor: Option<BudgetedVec<u8>>,
    family: usize,
    counts: [u64; ORDER.len()],
    verified: u64,
    previous_sequence: Option<[u8; 16]>,
    stage: Stage,
}

impl ImageProjection {
    pub(in crate::mvcc::native) fn new(namespace: DatabaseId, sequence: CommitSequence) -> Self {
        Self {
            namespace,
            sequence,
            cursor: None,
            family: 0,
            counts: [0; ORDER.len()],
            verified: 0,
            previous_sequence: None,
            stage: Stage::Publish,
        }
    }

    /// Each call visits at most one source or physical row, or advances one fixed family boundary.
    pub(in crate::mvcc::native) fn advance(
        &mut self,
        writer: &mut ImageWriter,
        progress: &mut RecordImageImportProgress,
        control: &StorageReadControl,
    ) -> BackupResult<bool> {
        control.check()?;
        let family = ORDER[self.family];
        match self.stage {
            Stage::Publish => {
                let connection = writer.physical().map_err(sqlite_error)?;
                if let Some((key, info)) = self
                    .next_record(connection, family, control)
                    .map_err(physical_error)?
                {
                    let length = info
                        .length
                        .ok_or_else(|| invalid("missing staged native image row"))?;
                    progress.admit_row(&key, length as u64, writer, control)?;
                    self.publish_next(writer.transaction(control)?, family, key, info, control)
                        .map_err(physical_error)?;
                } else {
                    self.next_family();
                    if matches!(self.stage, Stage::Verify) {
                        progress.flush(writer, control)?;
                    }
                }
            }
            // Restore admission keeps the staged file private throughout verification.
            Stage::Verify => self
                .verify_next(writer.physical().map_err(sqlite_error)?, family, control)
                .map_err(physical_error)?,
            Stage::Complete => (),
        }
        Ok(matches!(self.stage, Stage::Complete))
    }

    fn next_record(
        &self,
        connection: &Connection,
        family: Family,
        control: &StorageReadControl,
    ) -> PhysicalResult<Option<(BudgetedVec<u8>, read::Info)>> {
        let prefix = NativeRecordIdentity::family_prefix(family, control)?;
        let mut next = None;
        read::keys(
            connection,
            &prefix,
            self.cursor.as_deref(),
            1,
            control,
            &mut |key| {
                let mut owned = BudgetedVec::new(control.memory());
                owned.extend_from_slice(key).map_err(VersionError::from)?;
                next = Some(owned);
                Ok(Some(false))
            },
        )?;
        let Some(key) = next else { return Ok(None) };
        let _bindings = crate::read_control::reserve_bindings(control, &[&key])?;
        let info = read::info(connection, &key, self.sequence)?
            .ok_or_else(|| invalid("missing staged native image row"))?;
        Ok(Some((key, info)))
    }

    fn publish_next(
        &mut self,
        transaction: &Connection,
        family: Family,
        key: BudgetedVec<u8>,
        info: read::Info,
        control: &StorageReadControl,
    ) -> PhysicalResult<()> {
        read::value_from_info(
            transaction,
            &key,
            info,
            self.sequence,
            usize::MAX,
            control,
            &mut |record| {
                (|| -> PhysicalResult<()> {
                    let bytes = record
                        .and_then(|row| row.value)
                        .ok_or_else(|| invalid("missing staged native image row"))?;
                    let (identity, values) = decode_record(&key, bytes, control)?;
                    if family == Family::Sequences {
                        let NativeRecordOwner::Object {
                            identity: object, ..
                        } = identity.owner()
                        else {
                            unreachable!()
                        };
                        if self.previous_sequence == Some(object) {
                            return Err(invalid("native sequences share an object identity").into());
                        }
                        self.previous_sequence = Some(object);
                    }
                    publish_row(transaction, family, &values, control)
                })()
                .map_err(Error::into_version)
            },
        )?;
        self.counts[self.family] = self.counts[self.family]
            .checked_add(1)
            .ok_or_else(|| invalid("native image row count overflow"))?;
        self.cursor = Some(key);
        Ok(())
    }

    fn verify_next(
        &mut self,
        transaction: &Connection,
        family: Family,
        control: &StorageReadControl,
    ) -> PhysicalResult<()> {
        if let Some(row) = physical::next(
            transaction,
            family.layout(),
            self.cursor.as_deref(),
            control,
        )? {
            let values = family.layout().decode_values(&row, control)?;
            let owner = owners::for_row(transaction, self.namespace, family, &values, control)?;
            let identity = NativeRecordIdentity::new(family, owner)?;
            owners::validate(transaction, self.namespace, identity, &values, control)?;
            super::super::sequence_values::validate_image_pair(transaction, identity, control)?;
            super::super::backup::validation::validate_diskann(
                transaction,
                family,
                &values,
                control,
            )?;
            super::super::graph_lookup::validate_image_source(
                transaction,
                self.namespace,
                self.sequence,
                family,
                &values,
                control,
            )?;
            let record = NativeRecord::encode(family, owner, &values, control)?;
            read::value(
                transaction,
                record.key(),
                self.sequence,
                control,
                &mut |stored| {
                    if stored.and_then(|stored| stored.value) != Some(record.row()) {
                        return Err(invalid("native image physical row differs from its record"));
                    }
                    Ok(())
                },
            )?;
            self.cursor = Some(physical::physical_key(family.layout(), &values, control)?);
            self.verified = self
                .verified
                .checked_add(1)
                .ok_or_else(|| invalid("native image row count overflow"))?;
        } else {
            if self.verified != self.counts[self.family] {
                return Err(invalid("native image lost or duplicated physical rows").into());
            }
            self.next_family();
        }
        Ok(())
    }

    fn next_family(&mut self) {
        self.cursor = None;
        self.verified = 0;
        self.family += 1;
        if self.family == ORDER.len() {
            self.family = 0;
            self.stage = match self.stage {
                Stage::Publish => Stage::Verify,
                Stage::Verify | Stage::Complete => Stage::Complete,
            };
        }
    }
}
