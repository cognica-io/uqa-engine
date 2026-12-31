//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    invalid, value_error, ColumnStatistics, ColumnStats, IndexColumnStatistics, SQLError,
    INDEX_MAGIC, MAGIC, POPULATION_MAGIC, TAG_AVG_WIDTH, TAG_CORRELATION, TAG_DISTINCT_COUNT,
    TAG_DISTRIBUTION_ROW_COUNT, TAG_HISTOGRAM, TAG_INHERITED, TAG_LOCAL_STATS, TAG_MAX_VALUE,
    TAG_MCV_FREQUENCIES, TAG_MCV_VALUES, TAG_MIN_VALUE, TAG_NULL_COUNT, TAG_PG_STADISTINCT,
    TAG_ROW_COUNT,
};
use crate::cardinality::stats::columns::Builder;
use std::{cmp::Ordering, io::Read};
use uqa_core::{
    image_io::{
        decode_image,
        tagged::{
            expect_wire, read_bool, read_f32, read_field_header, read_i32, read_u64,
            skip_unknown_field, FieldHeader, WireType,
        },
        AsyncImageInput,
    },
    memory::{Budgeted, BudgetedVec, MemoryBudget, MemoryReservation, Produced, ProductionControl},
    value_image::ValueImageInput,
    CancellationToken, Value,
};

fn take<T>(value: Budgeted<T>, memory: &mut MemoryReservation) -> T {
    let (value, reservation) = value.into_parts();
    memory.absorb(reservation);
    value
}

async fn value(input: &mut AsyncImageInput<'_>) -> Result<Budgeted<Value>, SQLError> {
    ValueImageInput::read_from(input).await.map_err(value_error)
}

async fn read_singleton_value(
    input: &mut AsyncImageInput<'_>,
    header: FieldHeader,
    memory: &mut MemoryReservation,
) -> Result<Value, SQLError> {
    expect_wire(header, WireType::Values)?;
    if input.count().await? != 1 {
        return Err(invalid("singleton value count"));
    }
    Ok(take(value(input).await?, memory))
}

async fn read_values(
    input: &mut AsyncImageInput<'_>,
    header: FieldHeader,
    memory: &mut MemoryReservation,
) -> Result<Vec<Value>, SQLError> {
    expect_wire(header, WireType::Values)?;
    let count = input.count().await?;
    let mut values = BudgetedVec::new(input.memory);
    values.reserve(count)?;
    for _ in 0..count {
        values.push(take(value(input).await?, memory))?;
    }
    let (values, reservation) = values.into_parts();
    memory.absorb(reservation);
    Ok(values)
}

async fn read_frequencies(
    input: &mut AsyncImageInput<'_>,
    header: FieldHeader,
    memory: &mut MemoryReservation,
) -> Result<Vec<f64>, SQLError> {
    expect_wire(header, WireType::F64s)?;
    let count = input.count().await?;
    let mut frequencies = BudgetedVec::new(input.memory);
    frequencies.reserve(count)?;
    for _ in 0..count {
        frequencies.push(f64::from_bits(u64::from_le_bytes(input.array().await?)))?;
    }
    let (frequencies, reservation) = frequencies.into_parts();
    memory.absorb(reservation);
    Ok(frequencies)
}

struct PartialDistribution {
    distinct_count: Option<u64>,
    null_count: Option<u64>,
    row_count: Option<u64>,
    min_value: Option<Value>,
    max_value: Option<Value>,
    histogram: Vec<Value>,
    mcv_values: Vec<Value>,
    mcv_frequencies: Vec<f64>,
    avg_width: Option<i32>,
    inherited: Option<bool>,
    pg_stadistinct: Option<f32>,
    correlation: Option<f32>,
    distribution_row_count: Option<u64>,
    local_stats: Option<Box<ColumnStats>>,
}

impl PartialDistribution {
    fn new() -> Self {
        Self {
            distinct_count: None,
            null_count: None,
            row_count: None,
            min_value: None,
            max_value: None,
            histogram: Vec::new(),
            mcv_values: Vec::new(),
            mcv_frequencies: Vec::new(),
            avg_width: None,
            inherited: None,
            pg_stadistinct: None,
            correlation: None,
            distribution_row_count: None,
            local_stats: None,
        }
    }

    fn finish(self, memory: MemoryReservation) -> Result<Budgeted<ColumnStats>, SQLError> {
        let (Some(distinct_count), Some(null_count), Some(row_count)) =
            (self.distinct_count, self.null_count, self.row_count)
        else {
            return Err(invalid("missing required statistics counters"));
        };
        Ok(Budgeted::new(
            ColumnStats {
                distinct_count,
                null_count,
                min_value: self.min_value,
                max_value: self.max_value,
                row_count,
                distribution_row_count: self.distribution_row_count,
                avg_width: self.avg_width,
                inherited: self.inherited,
                pg_stadistinct: self.pg_stadistinct,
                correlation: self.correlation,
                histogram: self.histogram,
                mcv_values: self.mcv_values,
                mcv_frequencies: self.mcv_frequencies,
                local_stats: self.local_stats,
            },
            memory,
        ))
    }
}

async fn apply_common_field(
    input: &mut AsyncImageInput<'_>,
    header: FieldHeader,
    partial: &mut PartialDistribution,
    memory: &mut MemoryReservation,
) -> Result<bool, SQLError> {
    match header.tag {
        TAG_DISTINCT_COUNT => partial.distinct_count = Some(read_u64(input, header).await?),
        TAG_NULL_COUNT => partial.null_count = Some(read_u64(input, header).await?),
        TAG_ROW_COUNT => partial.row_count = Some(read_u64(input, header).await?),
        TAG_MIN_VALUE => {
            partial.min_value = Some(read_singleton_value(input, header, memory).await?);
        }
        TAG_MAX_VALUE => {
            partial.max_value = Some(read_singleton_value(input, header, memory).await?);
        }
        TAG_HISTOGRAM => partial.histogram = read_values(input, header, memory).await?,
        TAG_MCV_VALUES => partial.mcv_values = read_values(input, header, memory).await?,
        TAG_MCV_FREQUENCIES => {
            partial.mcv_frequencies = read_frequencies(input, header, memory).await?;
        }
        TAG_AVG_WIDTH => partial.avg_width = Some(read_i32(input, header).await?),
        TAG_INHERITED => partial.inherited = Some(read_bool(input, header).await?),
        TAG_PG_STADISTINCT => partial.pg_stadistinct = Some(read_f32(input, header).await?),
        TAG_CORRELATION => partial.correlation = Some(read_f32(input, header).await?),
        TAG_DISTRIBUTION_ROW_COUNT => {
            let value = read_u64(input, header).await?;
            if value == 0 {
                return Err(invalid("zero preserved distribution row count"));
            }
            partial.distribution_row_count = Some(value);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

async fn read_local_distribution(
    input: &mut AsyncImageInput<'_>,
    header: FieldHeader,
) -> Result<Budgeted<ColumnStats>, SQLError> {
    expect_wire(header, WireType::Record)?;
    let field_count = u64::from_le_bytes(input.array().await?);
    let mut previous_tag = None;
    let mut memory = input.memory.empty_reservation();
    let mut partial = PartialDistribution::new();
    for _ in 0..field_count {
        let nested = read_field_header(input, previous_tag).await?;
        previous_tag = Some(nested.tag);
        if nested.tag == TAG_LOCAL_STATS {
            return Err(invalid("nested local statistics"));
        }
        if !apply_common_field(input, nested, &mut partial, &mut memory).await? {
            skip_unknown_field(input, nested, 1).await?;
        }
    }
    partial.finish(memory)
}

async fn distribution(input: &mut AsyncImageInput<'_>) -> Result<Budgeted<ColumnStats>, SQLError> {
    let field_count = u64::from_le_bytes(input.array().await?);
    let mut previous_tag = None;
    let mut memory = input.memory.empty_reservation();
    let mut partial = PartialDistribution::new();
    for _ in 0..field_count {
        let header = read_field_header(input, previous_tag).await?;
        previous_tag = Some(header.tag);
        if header.tag == TAG_LOCAL_STATS {
            let box_reservation = input.memory.reserve(size_of::<ColumnStats>())?;
            memory.absorb(box_reservation);
            let local = read_local_distribution(input, header).await?;
            let (local_stats, local_memory) = local.into_parts();
            memory.absorb(local_memory);
            partial.local_stats = Some(Box::new(local_stats));
        } else if !apply_common_field(input, header, &mut partial, &mut memory).await? {
            skip_unknown_field(input, header, 0).await?;
        }
    }
    partial.finish(memory)
}

async fn increasing(
    left: &str,
    right: &str,
    input: &mut AsyncImageInput<'_>,
) -> Result<bool, SQLError> {
    for (left, right) in left
        .as_bytes()
        .chunks(4096)
        .zip(right.as_bytes().chunks(4096))
    {
        input.checkpoint().await?;
        match left.cmp(right) {
            Ordering::Less => return Ok(true),
            Ordering::Greater => return Ok(false),
            Ordering::Equal => {}
        }
    }
    input.cancellation.check()?;
    Ok(left.len() < right.len())
}

pub(super) fn read(
    reader: &mut dyn Read,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<ColumnStatistics, SQLError> {
    decode_image(reader, memory, cancellation, async |input| {
        read_from(input).await
    })
}

pub(super) async fn read_from(
    mut input: AsyncImageInput<'_>,
) -> Result<ColumnStatistics, SQLError> {
    let header = input.array::<8>().await?;
    if !matches!(header, MAGIC | POPULATION_MAGIC | INDEX_MAGIC) {
        return Err(invalid("version header"));
    }
    let count = input.count().await?;
    let index_count = if header == MAGIC {
        0
    } else {
        input.count().await?
    };
    let control = ProductionControl::new(input.memory, input.cancellation, input.cancellation);
    let mut table = read_columns(&mut input, count).await?;
    let mut indexes = super::super::IndexPopulations::default();
    let mut previous = None;
    for _ in 0..index_count {
        let identity = input.array::<16>().await?;
        if previous.is_some_and(|prior| prior >= identity) {
            return Err(invalid("index identity order"));
        }
        previous = Some(identity);
        let rows = u64::from_le_bytes(input.array().await?);
        let btree = if header == INDEX_MAGIC {
            match input.array::<1>().await? {
                [0] => None,
                [1] => Some(crate::cardinality::BTreeSample {
                    pages: u32::from_le_bytes(input.array().await?),
                    levels: u32::from_le_bytes(input.array().await?),
                    excluded: u64::from_le_bytes(input.array().await?),
                }),
                _ => return Err(invalid("B-tree sample tag")),
            }
        } else {
            None
        };
        let count = input.count().await?;
        let columns = read_columns(&mut input, count).await?;
        indexes.insert(
            identity,
            IndexColumnStatistics {
                rows,
                btree,
                columns,
            },
            control,
        )?;
    }
    input.end().await?;
    table.set_index_populations(indexes, control)?;
    Ok(table)
}

async fn read_columns(
    input: &mut AsyncImageInput<'_>,
    count: usize,
) -> Result<ColumnStatistics, SQLError> {
    let control = ProductionControl::new(input.memory, input.cancellation, input.cancellation);
    let mut columns = Builder::new(control);
    let mut pending: Option<(Produced<String>, Produced<ColumnStats>)> = None;
    for _ in 0..count {
        let name = input.text().await?;
        if name.is_empty() {
            return Err(invalid("column name order"));
        }
        if let Some((previous, _)) = &pending {
            if !increasing(previous, &name, input).await? {
                return Err(invalid("column name order"));
            }
        }
        if let Some((name, stats)) = pending.take() {
            columns.insert_owned(name, stats)?;
        }
        let (name, reservation) = name.into_parts();
        let name = control.finish(name, Some(reservation))?;
        let (stats, reservation) = distribution(input).await?.into_parts();
        pending = Some((name, control.finish(stats, Some(reservation))?));
    }
    if let Some((name, stats)) = pending {
        columns.insert_owned(name, stats)?;
    }
    columns.finish()
}
