//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native envelope for the canonical unit-vector sum.

use super::{
    decode_record, encode_row, invalid,
    NativeColumnType::{Blob, Integer, Text},
    NativeRecordFamily as Family, NativeRecordLayout,
};
use super::{owners, physical, NativeRecord};
use crate::mvcc::{codec, write, PhysicalResult};
use rusqlite::{params, types::ValueRef, Connection};
use uqa_core::memory::BudgetedVec;
use uqa_storage::{
    mvcc::{DatabaseId, VersionError},
    vector_index::decode_vector_bytes,
};
use uqa_storage::{
    mvcc::{RecordDeltaLayout, VersionResult},
    read_control::StorageReadControl,
    vector_index::SharedUnitSum,
};

pub(super) const SQL:&str="CREATE TABLE _uqa_mvcc_native_vector_sums (table_name TEXT NOT NULL, field TEXT NOT NULL, component INTEGER NOT NULL CHECK(component >= 0), summary BLOB NOT NULL CHECK(typeof(summary) = 'blob' AND length(summary) >= 8 AND length(summary) % 8 = 0), PRIMARY KEY (table_name, field, component)) WITHOUT ROWID";

pub(super) const LAYOUT: NativeRecordLayout = NativeRecordLayout {
    family: Family::VectorSums,
    table: "_uqa_mvcc_native_vector_sums",
    columns: &["table_name", "field", "component", "summary"],
    column_types: &[Text, Text, Integer, Blob],
    nullable: &[false; 4],
    primary_key: &[0, 1, 2],
    identity_columns: &[1, 2],
    object_owned: true,
};

/// A fixed-width logical page bounds the memory used by a version merge
/// independently of the number of dimensions in the field.
pub(crate) fn parts(dimensions: usize) -> impl Iterator<Item = std::ops::Range<usize>> {
    const COORDINATES: usize = (4 << 10) / size_of::<f64>();
    (0..dimensions)
        .step_by(COORDINATES)
        .map(move |offset| offset..dimensions.min(offset.saturating_add(COORDINATES)))
}

pub(in crate::mvcc) struct NativeVectorSums;

struct SummaryRow<'a> {
    table: &'a [u8],
    field: &'a [u8],
    component: i64,
    sum: &'a [u8],
}

fn record<'a>(
    key: &[u8],
    row: &'a [u8],
    control: &StorageReadControl,
) -> VersionResult<SummaryRow<'a>> {
    let (identity, values) = decode_record(key, row, control)?;
    if identity.family() != Family::VectorSums {
        return Err(invalid("invalid native vector summary family"));
    }
    let [ValueRef::Text(table), ValueRef::Text(field), ValueRef::Integer(component), ValueRef::Blob(sum)] =
        &values[..]
    else {
        return Err(invalid("invalid native vector summary columns"));
    };
    Ok(SummaryRow {
        table,
        field,
        component: *component,
        sum,
    })
}

impl RecordDeltaLayout<SharedUnitSum> for NativeVectorSums {
    fn decode(
        &self,
        key: &[u8],
        value: &[u8],
        control: &StorageReadControl,
    ) -> VersionResult<SharedUnitSum> {
        SharedUnitSum::decode(record(key, value, control)?.sum, control)
    }

    fn encode(
        &self,
        key: &[u8],
        template: &[u8],
        state: &SharedUnitSum,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        let SummaryRow {
            table,
            field,
            component,
            ..
        } = record(key, template, control)?;
        let payload = state.encode(control)?;
        encode_row(
            &[
                ValueRef::Text(table),
                ValueRef::Text(field),
                ValueRef::Integer(component),
                ValueRef::Blob(&payload),
            ],
            control,
        )
    }
}

/// Import the canonical population before installing change-capture triggers.
/// Stream one ordinal at a time in key order, including every tensor element.
pub(super) fn seed(connection: &Connection, control: &StorageReadControl) -> PhysicalResult<()> {
    let mut fields = connection
        .prepare("SELECT DISTINCT table_name,field FROM _vectors ORDER BY table_name,field")?;
    let mut ordinals=connection.prepare("SELECT vector FROM _vectors WHERE table_name=?1 AND field=?2 ORDER BY doc_id,vector_ordinal")?;
    let mut insert = connection.prepare(&format!(
        "INSERT INTO {} (table_name,field,component,summary) VALUES (?1,?2,?3,?4)",
        LAYOUT.table
    ))?;
    let mut fields = fields.query([])?;
    while let Some(row) = fields.next()? {
        control.check().map_err(VersionError::from)?;
        let table = row
            .get_ref(0)?
            .as_str()
            .map_err(|_| invalid("invalid vector table name"))?;
        let field = row
            .get_ref(1)?
            .as_str()
            .map_err(|_| invalid("invalid vector field"))?;
        let mut vectors = ordinals.query(params![table, field])?;
        let mut sum = SharedUnitSum::default();
        while let Some(row) = vectors.next()? {
            let bytes = codec::bytes(row, 0)?;
            let dimensions = u32::try_from(bytes.len() / size_of::<f32>())
                .map_err(|_| invalid("oversized native vector"))?;
            let vector =
                decode_vector_bytes(bytes, dimensions, control).map_err(VersionError::from)?;
            sum.edit(dimensions, control.memory())
                .map_err(VersionError::from)?
                .insert(&vector);
        }
        for range in parts(sum.dimensions()) {
            let offset = i64::try_from(range.start)
                .map_err(|_| invalid("oversized vector summary offset"))?;
            let payload = sum.encode_range(range, control)?;
            insert.execute(params![table, field, offset, &*payload])?;
        }
    }
    Ok(())
}

/// Add the materialized field summaries to the existing commit boundary.
pub(super) fn backfill(
    connection: &Connection,
    database: DatabaseId,
    control: &StorageReadControl,
) -> PhysicalResult<()> {
    let (identity, header, _) = codec::restoration_header(connection)?;
    if identity != database {
        return Err(VersionError::WrongDatabase.into());
    }
    seed(connection, control)?;
    let family = Family::VectorSums;
    physical::visit(connection, family.layout(), control, |values| {
        let owner = owners::for_row(connection, identity, family, values, control)?;
        let record = NativeRecord::encode(family, owner, values, control)?;
        write::stage_record(
            connection,
            record.key(),
            Some(record.row()),
            header.sequence,
            control,
        )
    })
}
