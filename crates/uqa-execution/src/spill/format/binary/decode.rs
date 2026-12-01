//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bounded binary spill decoding.

use crate::row_locks::shared_objects::CatalogTupleKey;
use std::collections::HashSet;

use uqa_core::memory::{Produced, ProductionControl};
use uqa_core::{TemporalValue, Value};

mod value;
use uqa_sql::ast::ColumnType;

use crate::batch::{Batch, ColumnIdentity, PhysicalLayout, PhysicalRow, RowSchema};
use crate::physical::ExecResult;
use crate::spill::format::spill_error;

use super::MAX_VALUE_DEPTH;

const ROW_METADATA_LOCK_ORIGINS: u64 = 1;

#[expect(
    clippy::too_many_lines,
    reason = "binary decoding validates tags, widths, and bounds before allocation"
)]
pub(crate) fn decode_batch(record: &[u8]) -> ExecResult<Batch> {
    let mut reader = BinaryReader::new(record);
    let physical_width = reader.read_count("schema physical width", 1)?;
    let column_count = reader.read_count("schema column count", 16)?;
    let mut columns = Vec::new();
    let mut identities = Vec::new();
    let mut types = Vec::new();
    let mut slots = Vec::new();
    columns
        .try_reserve_exact(column_count)
        .map_err(|error| spill_error(format!("cannot allocate spill schema: {error}")))?;
    identities
        .try_reserve_exact(column_count)
        .map_err(|error| {
            spill_error(format!("cannot allocate spill schema identities: {error}"))
        })?;
    slots
        .try_reserve_exact(column_count)
        .map_err(|error| spill_error(format!("cannot allocate spill schema slots: {error}")))?;
    types
        .try_reserve_exact(column_count)
        .map_err(|error| spill_error(format!("cannot allocate spill schema types: {error}")))?;
    for _ in 0..column_count {
        columns.push(reader.read_string("schema column")?);
        identities.push(reader.read_identity("schema identity")?);
        slots.push(reader.read_slot("schema logical slot", physical_width)?);
        types.push(reader.read_column_type("schema column type")?);
    }
    let alias_count = reader.read_count("schema alias count", 16)?;
    let mut aliases = Vec::new();
    aliases
        .try_reserve_exact(alias_count)
        .map_err(|error| spill_error(format!("cannot allocate spill schema aliases: {error}")))?;
    for _ in 0..alias_count {
        aliases.push((
            reader.read_identity("schema alias")?,
            reader.read_slot("schema alias slot", physical_width)?,
            reader.read_column_type("schema alias type")?,
        ));
    }
    let internal_count = reader.read_count("schema internal column count", 32)?;
    let mut internal = Vec::new();
    internal
        .try_reserve_exact(internal_count)
        .map_err(|error| {
            spill_error(format!(
                "cannot allocate spill schema internal columns: {error}"
            ))
        })?;
    for _ in 0..internal_count {
        let relation = reader.read_u64("schema internal relation")?;
        let attribute = u32::try_from(reader.read_u64("schema internal attribute")?)
            .map_err(|_| spill_error("schema internal attribute exceeds u32"))?;
        internal.push((
            uqa_sql::ast::InternalColumnRef::from_raw(relation, attribute),
            reader.read_slot("schema internal slot", physical_width)?,
            reader.read_column_type("schema internal column type")?,
        ));
    }
    let score_source_count = reader.read_count("schema score source count", 24)?;
    let mut score_sources = Vec::new();
    score_sources
        .try_reserve_exact(score_source_count)
        .map_err(|error| spill_error(format!("cannot allocate spill score sources: {error}")))?;
    for _ in 0..score_source_count {
        let qualifier = match reader.read_u64("schema score source qualifier flag")? {
            0 => None,
            1 => Some(reader.read_string("schema score source qualifier")?),
            value => {
                return Err(spill_error(format!(
                    "invalid schema score source qualifier flag {value}"
                )))
            }
        };
        let relation = reader.read_u64("schema score source relation")?;
        let attribute = u32::try_from(reader.read_u64("schema score source attribute")?)
            .map_err(|_| spill_error("schema score source attribute exceeds u32"))?;
        score_sources.push((
            qualifier,
            uqa_sql::ast::InternalColumnRef::from_raw(relation, attribute),
        ));
    }
    let wildcard_hidden_count = reader.read_count("schema wildcard-hidden count", 8)?;
    let mut wildcard_hidden = HashSet::with_capacity(wildcard_hidden_count);
    for _ in 0..wildcard_hidden_count {
        let position = reader.read_count("schema wildcard-hidden position", 1)?;
        if position >= column_count {
            return Err(spill_error(format!(
                "schema wildcard-hidden position {position} is outside logical width {column_count}"
            )));
        }
        if !wildcard_hidden.insert(position) {
            return Err(spill_error(format!(
                "duplicate schema wildcard-hidden position {position}"
            )));
        }
    }
    let mut schema = RowSchema::from_physical_layout(PhysicalLayout {
        columns,
        identities,
        types,
        slots,
        physical_width,
        aliases,
        internal,
        score_sources,
        wildcard_hidden,
    })
    .map_err(|error| spill_error(format!("invalid spill schema: {error}")))?;
    let row_metadata = reader.read_u64("row metadata flags")?;
    if row_metadata
        & !(ROW_METADATA_LOCK_ORIGINS
            | u64::from(super::collations::FLAG)
            | u64::from(super::presence::FLAG))
        != 0
    {
        return Err(spill_error(format!(
            "unsupported row metadata flags {row_metadata:#x}"
        )));
    }
    let has_lock_origins = row_metadata & ROW_METADATA_LOCK_ORIGINS != 0;
    if row_metadata & u64::from(super::collations::FLAG) != 0 {
        let binding_count = column_count
            .saturating_add(alias_count)
            .saturating_add(internal_count);
        schema = super::collations::decode(&mut reader, schema, binding_count)?;
    }
    if row_metadata & u64::from(super::presence::FLAG) != 0 {
        schema = super::presence::decode(&mut reader, schema)?;
    }

    let row_count = reader.read_count("batch row count", 8)?;
    let mut rows = Vec::new();
    rows.try_reserve_exact(row_count)
        .map_err(|error| spill_error(format!("cannot allocate spill rows: {error}")))?;
    for _ in 0..row_count {
        rows.push(reader.read_row(physical_width, has_lock_origins)?);
    }
    reader.finish("spill batch")?;
    Ok(Batch::from_physical_rows(schema, rows))
}

pub(crate) fn decode_physical_row_record(
    record: &[u8],
    physical_width: usize,
) -> ExecResult<PhysicalRow> {
    let mut reader = BinaryReader::new(record);
    let mut row = reader.read_row(physical_width, false)?;
    if reader.remaining() != 0 {
        row = row.with_tuple_origins(reader.read_lock_origins()?);
    }
    reader.finish("indexed spill row")?;
    Ok(row)
}

/// Read the sole value of a frozen constant record, admitting its decoded payload before allocation.
pub(crate) fn decode_constant_record(
    record: &[u8],
    control: &ProductionControl<'_>,
) -> ExecResult<Produced<Value>> {
    control.check()?;
    let mut reader = BinaryReader::new(record);
    if reader.read_count("row value count", 1)? != 1 {
        return Err(spill_error(
            "retained constant storage has invalid row width",
        ));
    }
    let value = reader.read_value_with_control(0, control)?;
    if reader.remaining() != 0 && reader.read_count("lock origin count", 32)? != 0 {
        return Err(spill_error(
            "retained constant storage has unexpected row origins",
        ));
    }
    reader.finish("indexed spill row")?;
    control.check()?;
    Ok(value)
}

/// The document `encode_document` wrote at the start of `bytes`, and the bytes after it.
pub(crate) fn decode_document(
    bytes: &[u8],
) -> ExecResult<(uqa_storage::document_store::Document, &[u8])> {
    let mut reader = BinaryReader::new(bytes);
    let Value::Map(fields) = reader.read_value(0)? else {
        return Err(spill_error("spilled document is not a map"));
    };
    Ok((fields, &bytes[reader.position..]))
}

pub(crate) struct BinaryReader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> BinaryReader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.position)
    }

    fn read_exact<const N: usize>(&mut self, description: &str) -> ExecResult<[u8; N]> {
        let end = self
            .position
            .checked_add(N)
            .ok_or_else(|| spill_error(format!("{description} offset overflow")))?;
        let slice = self
            .bytes
            .get(self.position..end)
            .ok_or_else(|| spill_error(format!("truncated {description}")))?;
        self.position = end;
        slice
            .try_into()
            .map_err(|_| spill_error(format!("invalid {description} width")))
    }

    pub(crate) fn read_u8(&mut self, description: &str) -> ExecResult<u8> {
        Ok(self.read_exact::<1>(description)?[0])
    }

    pub(crate) fn read_u64(&mut self, description: &str) -> ExecResult<u64> {
        self.read_exact::<8>(description).map(u64::from_le_bytes)
    }

    fn read_i64(&mut self, description: &str) -> ExecResult<i64> {
        self.read_exact::<8>(description).map(i64::from_le_bytes)
    }

    fn read_i32(&mut self, description: &str) -> ExecResult<i32> {
        self.read_exact::<4>(description).map(i32::from_le_bytes)
    }

    pub(crate) fn read_count(
        &mut self,
        description: &str,
        minimum_item_bytes: usize,
    ) -> ExecResult<usize> {
        let raw = self.read_u64(description)?;
        self.checked_count(raw, description, minimum_item_bytes)
    }

    fn checked_count(
        &self,
        raw: u64,
        description: &str,
        minimum_item_bytes: usize,
    ) -> ExecResult<usize> {
        let count = usize::try_from(raw)
            .map_err(|_| spill_error(format!("{description} exceeds address space")))?;
        if count > self.remaining().saturating_div(minimum_item_bytes.max(1)) {
            return Err(spill_error(format!("invalid {description} {count}")));
        }
        Ok(count)
    }

    fn read_bytes(&mut self, description: &str) -> ExecResult<&'a [u8]> {
        let length = usize::try_from(self.read_u64(description)?)
            .map_err(|_| spill_error(format!("{description} length exceeds address space")))?;
        let end = self
            .position
            .checked_add(length)
            .ok_or_else(|| spill_error(format!("{description} offset overflow")))?;
        let value = self
            .bytes
            .get(self.position..end)
            .ok_or_else(|| spill_error(format!("truncated {description}")))?;
        self.position = end;
        Ok(value)
    }

    pub(super) fn read_string(&mut self, description: &str) -> ExecResult<String> {
        let bytes = self.read_bytes(description)?;
        String::from_utf8(bytes.to_vec())
            .map_err(|error| spill_error(format!("invalid UTF-8 in {description}: {error}")))
    }

    pub(super) fn read_identity(&mut self, description: &str) -> ExecResult<ColumnIdentity> {
        let qualifier = self.read_string(description)?;
        let column = self.read_string(description)?;
        if column.is_empty() {
            return Err(spill_error(format!(
                "{description} has an empty column name"
            )));
        }
        Ok(if qualifier.is_empty() {
            ColumnIdentity::unqualified(column)
        } else {
            ColumnIdentity::qualified(qualifier, column)
        })
    }

    fn read_column_type(&mut self, description: &str) -> ExecResult<Option<ColumnType>> {
        let encoded = self.read_string(description)?;
        if encoded.is_empty() {
            return Ok(None);
        }
        serde_json::from_str(&encoded)
            .map(Some)
            .map_err(|error| spill_error(format!("invalid {description}: {error}")))
    }

    fn read_slot(&mut self, description: &str, physical_width: usize) -> ExecResult<Option<usize>> {
        let encoded = self.read_u64(description)?;
        if encoded == u64::MAX {
            return Ok(None);
        }
        let slot = usize::try_from(encoded)
            .map_err(|_| spill_error(format!("{description} exceeds address space")))?;
        if slot >= physical_width {
            return Err(spill_error(format!(
                "{description} {slot} is outside physical width {physical_width}"
            )));
        }
        Ok(Some(slot))
    }

    fn read_row(
        &mut self,
        expected_values: usize,
        has_lock_origins: bool,
    ) -> ExecResult<PhysicalRow> {
        let value_count = self.read_count("row value count", 1)?;
        if value_count != expected_values {
            return Err(spill_error(format!(
                "spill row has {value_count} values for {expected_values} columns"
            )));
        }
        let mut values = Vec::new();
        values
            .try_reserve_exact(value_count)
            .map_err(|error| spill_error(format!("cannot allocate spill row: {error}")))?;
        for _ in 0..value_count {
            values.push(self.read_value(0)?);
        }
        let row = PhysicalRow::from_values(values);
        if !has_lock_origins {
            return Ok(row);
        }
        Ok(row.with_tuple_origins(self.read_lock_origins()?))
    }

    fn read_lock_origins(&mut self) -> ExecResult<Vec<crate::RowLockTupleOrigin>> {
        let raw = self.read_u64("lock origin count")?;
        let tagged = raw & super::TYPED_ORIGINS != 0;
        let origin_count =
            self.checked_count(raw & !super::TYPED_ORIGINS, "lock origin count", 32)?;
        let mut origins = Vec::new();
        origins
            .try_reserve_exact(origin_count)
            .map_err(|error| spill_error(format!("cannot allocate lock origins: {error}")))?;
        for _ in 0..origin_count {
            let qualifier = self.read_string("lock origin qualifier")?;
            let scan_qualifier = self.read_string("lock origin scan qualifier")?;
            let storage_name = self.read_string("lock origin storage")?;
            let tag = if tagged {
                self.read_u8("lock origin tag")?
            } else {
                0
            };
            let tuple = match tag {
                0 => crate::RowLockTuple::Document(self.read_u64("lock origin doc id")?),
                1 => crate::RowLockTuple::Catalog(CatalogTupleKey::Oid {
                    class_id: u32::from_le_bytes(self.read_exact("catalog class")?),
                    oid: u32::from_le_bytes(self.read_exact("catalog tuple OID")?),
                }),
                2 => crate::RowLockTuple::Catalog(CatalogTupleKey::Named {
                    class_id: u32::from_le_bytes(self.read_exact("catalog class")?),
                    name: self.read_string("catalog tuple key")?.into(),
                }),
                _ => return Err(spill_error(format!("invalid lock origin tag {tag}"))),
            };
            origins.push(crate::RowLockTupleOrigin {
                qualifier: qualifier.into(),
                scan_qualifier: scan_qualifier.into(),
                storage_name: storage_name.into(),
                tuple,
            });
        }
        Ok(origins)
    }

    pub(crate) fn read_value(&mut self, depth: usize) -> ExecResult<Value> {
        Ok(self
            .read_value_with_control(depth, &ProductionControl::uncontrolled())?
            .into_uncontrolled()
            .expect("ordinary spill value"))
    }

    fn read_temporal(&mut self) -> ExecResult<TemporalValue> {
        match self.read_u8("temporal tag")? {
            0 => Ok(TemporalValue::Date {
                days: self.read_i32("date")?,
            }),
            1 => Ok(TemporalValue::Time {
                micros: self.read_i64("time")?,
            }),
            2 => Ok(TemporalValue::TimeTz {
                micros: self.read_i64("time with time zone")?,
                offset_seconds: self.read_i32("time zone offset")?,
            }),
            3 => Ok(TemporalValue::Timestamp {
                postgres_micros: self.read_i64("timestamp")?,
            }),
            4 => Ok(TemporalValue::TimestampTz {
                postgres_micros: self.read_i64("timestamp with time zone")?,
            }),
            5 => Ok(TemporalValue::Interval {
                months: self.read_i32("interval months")?,
                days: self.read_i32("interval days")?,
                micros: self.read_i64("interval micros")?,
            }),
            tag => Err(spill_error(format!("invalid temporal tag {tag}"))),
        }
    }

    pub(crate) fn finish(self, description: &str) -> ExecResult<()> {
        if self.position == self.bytes.len() {
            Ok(())
        } else {
            Err(spill_error(format!(
                "{description} has {} trailing bytes",
                self.bytes.len() - self.position
            )))
        }
    }
}
