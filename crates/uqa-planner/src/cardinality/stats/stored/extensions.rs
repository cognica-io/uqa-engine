//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Extensible per-table column statistics metadata stored under `_metadata`, decoupled from `_column_stats`.

use super::{Decoder, Result, StoredColumnStats, StoredColumnStatsError};
use crate::cardinality::stats::{
    columns::{Builder, IndexPopulations},
    ColumnStatistics, ColumnStats, IndexColumnStatistics,
};
use std::collections::BTreeMap;
use uqa_core::{
    memory::{MemoryReservation, Produced},
    Value,
};

/// Metadata key prefix for per-table extended column statistics (bound by `object_id`).
pub const EXTENSIONS_METADATA_PREFIX: &str = "uqa.statistics.extensions.v1:";

/// Build the canonical `_metadata` key for a table's extended column statistics.
pub fn extensions_metadata_key(table_name: &str) -> String {
    format!("{EXTENSIONS_METADATA_PREFIX}{table_name}")
}

/// Outcome of an in-place DDL edit (column rename or drop) on stored statistics extensions.
#[derive(Debug, PartialEq, Eq)]
pub enum ExtensionsEdit {
    Unchanged,
    Updated(String),
    Delete,
}

#[derive(serde::Serialize)]
struct LocalPayload<'a> {
    d: u64,
    n: u64,
    r: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    w: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sd: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    correlation: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dr: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max: Option<&'a Value>,
    h: &'a [Value],
    mv: &'a [Value],
    mf: &'a [f64],
}

#[derive(serde::Serialize)]
struct ColumnExtensionPayload<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    w: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    i: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sd: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    correlation: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dr: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    l: Option<LocalPayload<'a>>,
}

#[derive(serde::Serialize)]
struct TableExtensionsPayload<'a> {
    object_id: [u8; 16],
    columns: BTreeMap<&'a str, ColumnExtensionPayload<'a>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    indexes: BTreeMap<u128, IndexPayload<'a>>,
}

#[derive(serde::Serialize)]
struct IndexPayload<'a> {
    rows: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    btree: Option<crate::cardinality::BTreeSample>,
    columns: BTreeMap<&'a str, LocalPayload<'a>>,
}

impl<'a> From<&'a ColumnStats> for LocalPayload<'a> {
    fn from(stats: &'a ColumnStats) -> Self {
        Self {
            d: stats.distinct_count,
            n: stats.null_count,
            r: stats.row_count,
            w: stats.avg_width,
            sd: stats.pg_stadistinct,
            correlation: stats.correlation,
            dr: stats.distribution_row_count,
            min: stats.min_value.as_ref(),
            max: stats.max_value.as_ref(),
            h: &stats.histogram,
            mv: &stats.mcv_values,
            mf: &stats.mcv_frequencies,
        }
    }
}

fn has_extensions(stats: &ColumnStats) -> bool {
    stats.avg_width.is_some()
        || stats.inherited.is_some()
        || stats.pg_stadistinct.is_some()
        || stats.correlation.is_some()
        || stats.distribution_row_count.is_some()
        || stats.local_stats.is_some()
}

/// Encode extended statistics for all columns of a table as a deterministic JSON metadata payload.
/// Returns `Ok(None)` when no column carries extended metadata.
pub fn encode_table_extensions(
    object_id: [u8; 16],
    stats: &ColumnStatistics,
) -> std::result::Result<Option<String>, serde_json::Error> {
    let mut columns = BTreeMap::new();
    for (name, cs) in stats.iter() {
        if !has_extensions(cs) {
            continue;
        }
        let local = cs.local_stats.as_deref().map(LocalPayload::from);
        columns.insert(
            name.as_str(),
            ColumnExtensionPayload {
                w: cs.avg_width,
                i: cs.inherited,
                sd: cs.pg_stadistinct,
                correlation: cs.correlation,
                dr: cs.distribution_row_count,
                l: local,
            },
        );
    }
    let indexes = stats
        .index_statistics()
        .map(|(id, statistics)| {
            let columns = statistics
                .columns
                .iter()
                .map(|(name, stats)| (name.as_str(), LocalPayload::from(stats)))
                .collect();
            (
                u128::from_be_bytes(*id),
                IndexPayload {
                    rows: statistics.rows,
                    btree: statistics.btree,
                    columns,
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    if columns.is_empty() && indexes.is_empty() {
        return Ok(None);
    }
    serde_json::to_string(&TableExtensionsPayload {
        object_id,
        columns,
        indexes,
    })
    .map(Some)
}

/// Apply stored per-table extended statistics onto a decoded map of core `_column_stats`.
/// Records bound to a different `object_id`, unknown JSON fields, and columns absent from `stats` are ignored cleanly.
pub fn apply_table_extensions_ordinary(
    stats: &mut BTreeMap<String, ColumnStats>,
    object_id: [u8; 16],
    json: &str,
) -> Result<()> {
    let decoder = Decoder::Ordinary;
    let Some(columns_json) = matching_fields(json, object_id, decoder)?.columns else {
        return Ok(());
    };
    apply_ordinary_columns(stats, columns_json, decoder)
}

fn apply_ordinary_columns(
    stats: &mut BTreeMap<String, ColumnStats>,
    columns_json: &str,
    decoder: Decoder<'_>,
) -> Result<()> {
    decoder.object_fields(columns_json, |column_name, ext_json| {
        let Some(target) = stats.get_mut(column_name) else {
            return Ok(());
        };
        let mut memory = None;
        apply_column_extension(column_name, ext_json, target, &mut memory, decoder)
    })
}

/// Restore both heap and index populations from the metadata of this table generation.
pub fn restore_table_statistics(
    mut stats: BTreeMap<String, ColumnStats>,
    object_id: [u8; 16],
    json: &str,
) -> Result<ColumnStatistics> {
    let decoder = Decoder::Ordinary;
    let fields = matching_fields(json, object_id, decoder)?;
    if let Some(columns) = fields.columns {
        apply_ordinary_columns(&mut stats, columns, decoder)?;
    }
    let mut statistics = ColumnStatistics::from(stats);
    statistics.set_index_populations(read_indexes(fields.indexes, decoder)?, decoder.control())?;
    Ok(statistics)
}

pub(super) fn apply_table_extensions_controlled(
    columns: &mut Builder,
    object_id: [u8; 16],
    json: &str,
    decoder: Decoder<'_>,
) -> Result<IndexPopulations> {
    let fields = matching_fields(json, object_id, decoder)?;
    if let Some(columns_json) = fields.columns {
        decoder.object_fields(columns_json, |column_name, ext_json| {
            columns.update_if_present(column_name, |target, memory| {
                apply_column_extension(column_name, ext_json, target, memory, decoder)
            })
        })?;
    }
    read_indexes(fields.indexes, decoder)
}

#[derive(Default)]
struct ExtensionFields<'a> {
    columns: Option<&'a str>,
    indexes: Option<&'a str>,
}

fn matching_fields<'raw>(
    json: &'raw str,
    object_id: [u8; 16],
    decoder: Decoder<'_>,
) -> Result<ExtensionFields<'raw>> {
    decoder.control().check()?;
    let mut stored_object_id: Option<[u8; 16]> = None;
    let mut fields = ExtensionFields::default();
    decoder.object_fields(json, |key, value| {
        match key {
            "object_id" if value != "null" => {
                stored_object_id = Some(serde_json::from_str::<[u8; 16]>(value)?);
            }
            "columns" if value != "null" => fields.columns = Some(value),
            "indexes" if value != "null" => fields.indexes = Some(value),
            _ => {}
        }
        Ok(())
    })?;
    if stored_object_id.is_some_and(|stored| stored != object_id) {
        return Ok(ExtensionFields::default());
    }
    Ok(fields)
}

fn read_indexes(raw: Option<&str>, decoder: Decoder<'_>) -> Result<IndexPopulations> {
    let mut indexes = IndexPopulations::default();
    if let Some(raw) = raw {
        decoder.object_fields(raw, |key, record| {
            let id = key.parse::<u128>().map_err(|_| {
                StoredColumnStatsError::Invalid("invalid statistics index identity".into())
            })?;
            let mut row_count = None;
            let mut attributes = None;
            let mut btree = None;
            decoder.object_fields(record, |field, value| {
                match field {
                    "rows" => row_count = Some(serde_json::from_str(value)?),
                    "btree" => btree = Some(serde_json::from_str(value)?),
                    "columns" => attributes = Some(value),
                    _ => {}
                }
                Ok(())
            })?;
            let (Some(rows), Some(attributes)) = (row_count, attributes) else {
                return Err(StoredColumnStatsError::Invalid(
                    "incomplete index statistics".into(),
                ));
            };
            let mut columns = Builder::stored(decoder.control());
            decoder.object_fields(attributes, |name, value| {
                Ok(columns.insert(name, read_local_object(name, value, decoder)?)?)
            })?;
            indexes.insert(
                id.to_be_bytes(),
                IndexColumnStatistics {
                    rows,
                    btree,
                    columns: columns.finish()?,
                },
                decoder.control(),
            )?;
            Ok(())
        })?;
    }
    Ok(indexes)
}

fn apply_column_extension(
    column_name: &str,
    ext_json: &str,
    target: &mut ColumnStats,
    memory: &mut Option<MemoryReservation>,
    decoder: Decoder<'_>,
) -> Result<()> {
    let control = decoder.control();
    control.check()?;
    let mut width: Option<i32> = None;
    let mut inherited: Option<bool> = None;
    let mut pg_stadistinct: Option<f32> = None;
    let mut correlation: Option<f32> = None;
    let mut distribution_row_count: Option<u64> = None;
    let mut local_json: Option<&str> = None;
    decoder.object_fields(ext_json, |key, value| {
        match key {
            "w" if value != "null" => width = Some(serde_json::from_str(value)?),
            "i" if value != "null" => inherited = Some(serde_json::from_str(value)?),
            "sd" if value != "null" => pg_stadistinct = Some(serde_json::from_str(value)?),
            "correlation" if value != "null" => correlation = Some(serde_json::from_str(value)?),
            "dr" if value != "null" => {
                let rows = serde_json::from_str::<u64>(value)?;
                if rows == 0 {
                    return Err(StoredColumnStatsError::Invalid(format!(
                        "zero preserved distribution row count for column `{column_name}`"
                    )));
                }
                distribution_row_count = Some(rows);
            }
            "l" if value != "null" => local_json = Some(value),
            _ => {}
        }
        Ok(())
    })?;
    target.avg_width = width;
    target.inherited = inherited;
    target.pg_stadistinct = pg_stadistinct;
    target.correlation = correlation;
    target.distribution_row_count = distribution_row_count;
    if let Some(local_json) = local_json {
        if target.local_stats.is_some() {
            return Err(StoredColumnStatsError::Invalid(format!(
                "duplicate local statistics for column `{column_name}`"
            )));
        }
        let local_stats = read_local_object(column_name, local_json, decoder)?;
        let box_memory = control.reserve(size_of::<ColumnStats>())?;
        let (local_value, local_memory) = local_stats.into_parts();
        *memory = control.combine(memory.take(), box_memory);
        *memory = control.combine(memory.take(), local_memory);
        target.local_stats = Some(Box::new(local_value));
    }
    Ok(())
}

fn read_local_object(
    column_name: &str,
    local_json: &str,
    decoder: Decoder<'_>,
) -> Result<Produced<ColumnStats>> {
    let mut distinct = None;
    let mut nulls = None;
    let mut rows = None;
    let mut width: Option<i32> = None;
    let mut pg_stadistinct: Option<f32> = None;
    let mut correlation: Option<f32> = None;
    let mut distribution_row_count = None;
    let mut min: Option<&str> = None;
    let mut max: Option<&str> = None;
    let mut histogram: Option<&str> = None;
    let mut mcv_values: Option<&str> = None;
    let mut mcv_frequencies: Option<&str> = None;
    decoder.object_fields(local_json, |key, value| {
        match key {
            "d" => distinct = Some(serde_json::from_str::<i64>(value)?),
            "n" => nulls = Some(serde_json::from_str::<i64>(value)?),
            "r" => rows = Some(serde_json::from_str::<i64>(value)?),
            "dr" if value != "null" => distribution_row_count = Some(serde_json::from_str(value)?),
            "w" if value != "null" => width = Some(serde_json::from_str::<i32>(value)?),
            "sd" if value != "null" => pg_stadistinct = Some(serde_json::from_str::<f32>(value)?),
            "correlation" if value != "null" => {
                correlation = Some(serde_json::from_str::<f32>(value)?);
            }
            "min" if value != "null" => min = Some(value),
            "max" if value != "null" => max = Some(value),
            "h" => histogram = Some(value),
            "mv" => mcv_values = Some(value),
            "mf" => mcv_frequencies = Some(value),
            _ => {}
        }
        Ok(())
    })?;
    let local_row = StoredColumnStats {
        column_name,
        distinct_count: distinct.ok_or_else(|| {
            StoredColumnStatsError::Invalid(format!(
                "missing local distinct_count for column `{column_name}`"
            ))
        })?,
        null_count: nulls.ok_or_else(|| {
            StoredColumnStatsError::Invalid(format!(
                "missing local null_count for column `{column_name}`"
            ))
        })?,
        min_value: min,
        max_value: max,
        row_count: rows.ok_or_else(|| {
            StoredColumnStatsError::Invalid(format!(
                "missing local row_count for column `{column_name}`"
            ))
        })?,
        histogram_json: histogram.unwrap_or("[]"),
        mcv_values_json: mcv_values.unwrap_or("[]"),
        mcv_frequencies_json: mcv_frequencies.unwrap_or("[]"),
    };
    let (mut stats, memory) = local_row.read(decoder)?.into_parts();
    stats.avg_width = width;
    stats.inherited = Some(false);
    stats.distribution_row_count = distribution_row_count;
    stats.pg_stadistinct = pg_stadistinct;
    stats.correlation = correlation;
    stats.local_stats = None;
    Ok(decoder.control().finish(stats, memory)?)
}

fn parse_extensions_for_edit(
    json: &str,
    object_id: [u8; 16],
) -> Result<Option<serde_json::Map<String, serde_json::Value>>> {
    let root: serde_json::Map<String, serde_json::Value> = serde_json::from_str(json)?;
    if let Some(id_val) = root.get("object_id") {
        let stored: [u8; 16] = serde_json::from_value(id_val.clone())?;
        if stored != object_id {
            return Ok(None);
        }
    }
    Ok(Some(root))
}

/// Re-key one column entry inside a stored statistics extensions record during `ALTER TABLE RENAME COLUMN`, preserving unknown fields.
pub fn rename_column_in_extensions(
    json: &str,
    object_id: [u8; 16],
    from: &str,
    to: &str,
) -> Result<ExtensionsEdit> {
    if from == to {
        return Ok(ExtensionsEdit::Unchanged);
    }
    let Some(mut root) = parse_extensions_for_edit(json, object_id)? else {
        return Ok(ExtensionsEdit::Delete);
    };
    let Some(columns) = root
        .get_mut("columns")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return Ok(ExtensionsEdit::Unchanged);
    };
    let Some(entry) = columns.remove(from) else {
        return Ok(ExtensionsEdit::Unchanged);
    };
    columns.insert(to.to_owned(), entry);
    Ok(ExtensionsEdit::Updated(serde_json::to_string(&root)?))
}

/// Remove one dropped column entry from a stored statistics extensions record during `ALTER TABLE DROP COLUMN`, preserving unknown fields.
pub fn remove_column_in_extensions(
    json: &str,
    object_id: [u8; 16],
    column: &str,
) -> Result<ExtensionsEdit> {
    let Some(mut root) = parse_extensions_for_edit(json, object_id)? else {
        return Ok(ExtensionsEdit::Delete);
    };
    let Some(columns) = root
        .get_mut("columns")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return Ok(ExtensionsEdit::Unchanged);
    };
    if columns.remove(column).is_none() {
        return Ok(ExtensionsEdit::Unchanged);
    }
    if columns.is_empty() && !root.contains_key("indexes") {
        return Ok(ExtensionsEdit::Delete);
    }
    Ok(ExtensionsEdit::Updated(serde_json::to_string(&root)?))
}
