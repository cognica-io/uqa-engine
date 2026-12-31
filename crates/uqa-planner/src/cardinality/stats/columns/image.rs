//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Extensible native statistics images retain the exact distributions consulted by the planner.

use super::{ColumnStatistics, ColumnStats, IndexColumnStatistics, SQLError};
use std::io::Write;
use uqa_core::{
    image_io::{tagged::TaggedBuf, ImageDecoder, ImageOutput},
    memory::{MemoryBudget, MemoryReservation},
    value_image::{ValueImageError, ValueImageReader},
    CancellationToken, Value,
};

mod input;
#[cfg(test)]
mod tests;

const MAGIC: [u8; 8] = *b"UQACST01";
const POPULATION_MAGIC: [u8; 8] = *b"UQACST02";
const INDEX_MAGIC: [u8; 8] = *b"UQACST03";

const TAG_DISTINCT_COUNT: u16 = 1;
const TAG_NULL_COUNT: u16 = 2;
const TAG_ROW_COUNT: u16 = 3;
const TAG_MIN_VALUE: u16 = 4;
const TAG_MAX_VALUE: u16 = 5;
const TAG_HISTOGRAM: u16 = 6;
const TAG_MCV_VALUES: u16 = 7;
const TAG_MCV_FREQUENCIES: u16 = 8;
const TAG_AVG_WIDTH: u16 = 9;
const TAG_INHERITED: u16 = 10;
const TAG_PG_STADISTINCT: u16 = 11;
const TAG_DISTRIBUTION_ROW_COUNT: u16 = 12;
const TAG_LOCAL_STATS: u16 = 13;
const TAG_CORRELATION: u16 = 14;

fn invalid(message: &'static str) -> SQLError {
    SQLError::Routine {
        sqlstate: "XX001".into(),
        message: format!("invalid column statistics image: {message}"),
    }
}

fn value_error(error: ValueImageError) -> SQLError {
    match error {
        ValueImageError::Invalid(message) => invalid(message),
        ValueImageError::Memory(error) => error.into(),
        ValueImageError::Cancelled(error) => error.into(),
        ValueImageError::Io(error) => SQLError::Host(std::sync::Arc::new(error)),
    }
}

fn field_count(stats: &ColumnStats, include_local: bool) -> u64 {
    3u64 + u64::from(stats.min_value.is_some())
        + u64::from(stats.max_value.is_some())
        + u64::from(!stats.histogram.is_empty())
        + u64::from(!stats.mcv_values.is_empty())
        + u64::from(!stats.mcv_frequencies.is_empty())
        + u64::from(stats.avg_width.is_some())
        + u64::from(stats.inherited.is_some())
        + u64::from(stats.pg_stadistinct.is_some())
        + u64::from(stats.correlation.is_some())
        + u64::from(stats.distribution_row_count.is_some())
        + u64::from(include_local && stats.local_stats.is_some())
}

#[derive(Clone, Copy)]
enum DistStage {
    Header,
    MinValue,
    MaxValue,
    HistogramHeader,
    HistogramItem(usize),
    MCVValuesHeader,
    MCVValuesItem(usize),
    MCVFrequenciesHeader,
    MCVFrequenciesItem(usize),
    Extensions,
    LocalStats,
    Correlation,
}

struct Distribution<'a> {
    stats: &'a ColumnStats,
    // A local population is the only nested record. Keep its enclosing
    // distribution so that later parent tags resume after the child.
    parent: Option<&'a ColumnStats>,
    stage: DistStage,
}

impl<'a> Distribution<'a> {
    fn new(stats: &'a ColumnStats, parent: Option<&'a ColumnStats>) -> Self {
        Self {
            stats,
            parent,
            stage: DistStage::Header,
        }
    }
}

#[derive(Clone, Copy)]
enum State {
    Active,
    Complete,
    Failed,
}

struct ValueReader<'a> {
    reader: Box<ValueImageReader<'a, 'a>>,
    _memory: MemoryReservation,
}

impl<'a> ValueReader<'a> {
    fn new(
        value: &'a Value,
        memory: &'a MemoryBudget,
        cancellation: &'a CancellationToken,
    ) -> Result<Self, SQLError> {
        let reservation = memory.reserve(size_of::<ValueImageReader<'_, '_>>())?;
        Ok(Self {
            reader: Box::new(ValueImageReader::new(value, memory, cancellation)),
            _memory: reservation,
        })
    }
}

/// Borrowed native distributions in a tagged wire representation with admitted active value traversal. Reads emit at most 16 KiB and check cancellation between at most 4 KiB copies; no column or value corpus is copied. Numeric values retain Core's controlled formatting contract.
pub struct ColumnStatisticsImageReader<'a, I> {
    entries: I,
    column_entries: fn(&'a ColumnStatistics) -> I,
    indexes: Option<uqa_core::memory::BudgetedMapIter<'a, [u8; 16], IndexColumnStatistics>>,
    buf: TaggedBuf<64>,
    buf_offset: usize,
    name: &'a [u8],
    name_offset: usize,
    distribution: Option<Distribution<'a>>,
    value: Option<ValueReader<'a>>,
    memory: &'a MemoryBudget,
    cancellation: &'a CancellationToken,
    state: State,
}

impl ColumnStatistics {
    /// Select this immutable generation without walking its columns. The enclosing capture owns its original retention allowance.
    pub fn image_reader<'a>(
        &'a self,
        memory: &'a MemoryBudget,
        cancellation: &'a CancellationToken,
    ) -> Result<
        ColumnStatisticsImageReader<'a, impl Iterator<Item = (&'a String, &'a ColumnStats)>>,
        SQLError,
    > {
        cancellation.check()?;
        let mut buf = TaggedBuf::<64>::new();
        let indexes = self.2.as_ref().map(|indexes| indexes.entries.iter());
        buf.put_raw(if indexes.is_some() {
            &INDEX_MAGIC
        } else {
            &MAGIC
        });
        buf.put_count(self.len() as u64);
        if let Some(indexes) = &indexes {
            buf.put_count(indexes.len() as u64);
        }
        Ok(ColumnStatisticsImageReader {
            entries: self.iter(),
            column_entries: ColumnStatistics::iter,
            indexes,
            buf,
            buf_offset: 0,
            name: &[],
            name_offset: 0,
            distribution: None,
            value: None,
            memory,
            cancellation,
            state: State::Active,
        })
    }

    /// Reconstruct a privately owned immutable generation. Every payload and map node keeps its original decoding allowance through shared clones; no analysis, sorting or publication is performed.
    pub fn read_image(
        reader: &mut dyn std::io::Read,
        memory: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<Self, SQLError> {
        input::read(reader, memory, cancellation)
    }

    /// Retain native distributions across byte/poll windows using the same strict image grammar as synchronous input.
    pub fn image_input(
        memory: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<ImageDecoder<Self, SQLError>, SQLError> {
        Ok(ImageDecoder::new(
            memory,
            cancellation,
            |mut reader| async move { input::read_from(reader.input()).await },
        )?)
    }
}

impl<'a, I: Iterator<Item = (&'a String, &'a ColumnStats)>> ColumnStatisticsImageReader<'a, I> {
    fn put_distribution_header(&mut self, stats: &ColumnStats, is_local: bool) {
        let count = field_count(stats, !is_local);
        if is_local {
            self.buf.put_record_header(TAG_LOCAL_STATS, false, count);
        } else {
            self.buf.put_count(count);
        }
        self.buf
            .put_u64(TAG_DISTINCT_COUNT, true, stats.distinct_count);
        self.buf.put_u64(TAG_NULL_COUNT, true, stats.null_count);
        self.buf.put_u64(TAG_ROW_COUNT, true, stats.row_count);
    }

    fn put_distribution_extensions(&mut self, stats: &ColumnStats) {
        if let Some(avg_width) = stats.avg_width {
            self.buf.put_i32(TAG_AVG_WIDTH, false, avg_width);
        }
        if let Some(inherited) = stats.inherited {
            self.buf.put_bool(TAG_INHERITED, false, inherited);
        }
        if let Some(pg_stadistinct) = stats.pg_stadistinct {
            self.buf.put_f32(TAG_PG_STADISTINCT, false, pg_stadistinct);
        }
        if let Some(dist_rows) = stats.distribution_row_count {
            self.buf
                .put_u64(TAG_DISTRIBUTION_ROW_COUNT, false, dist_rows);
        }
    }

    fn emit_value(&mut self, val: &'a Value) -> Result<bool, SQLError> {
        self.value = Some(ValueReader::new(val, self.memory, self.cancellation)?);
        Ok(true)
    }

    fn next_distribution_chunk(&mut self) -> Result<bool, SQLError> {
        let Some(dist) = &mut self.distribution else {
            return Ok(false);
        };
        let (stats, is_local, stage) = (dist.stats, dist.parent.is_some(), dist.stage);
        match stage {
            DistStage::Header => {
                dist.stage = DistStage::MinValue;
                self.put_distribution_header(stats, is_local);
                return Ok(true);
            }
            DistStage::MinValue => {
                dist.stage = DistStage::MaxValue;
                if let Some(val) = stats.min_value.as_ref() {
                    self.buf.put_values_header(TAG_MIN_VALUE, true, 1);
                    return self.emit_value(val);
                }
            }
            DistStage::MaxValue => {
                dist.stage = DistStage::HistogramHeader;
                if let Some(val) = stats.max_value.as_ref() {
                    self.buf.put_values_header(TAG_MAX_VALUE, true, 1);
                    return self.emit_value(val);
                }
            }
            DistStage::HistogramHeader if !stats.histogram.is_empty() => {
                dist.stage = DistStage::HistogramItem(0);
                self.buf
                    .put_values_header(TAG_HISTOGRAM, true, stats.histogram.len() as u64);
                return Ok(true);
            }
            DistStage::HistogramHeader => dist.stage = DistStage::MCVValuesHeader,
            DistStage::HistogramItem(i) => {
                if let Some(val) = stats.histogram.get(i) {
                    dist.stage = DistStage::HistogramItem(i + 1);
                    return self.emit_value(val);
                }
                dist.stage = DistStage::MCVValuesHeader;
            }
            DistStage::MCVValuesHeader if !stats.mcv_values.is_empty() => {
                dist.stage = DistStage::MCVValuesItem(0);
                self.buf
                    .put_values_header(TAG_MCV_VALUES, true, stats.mcv_values.len() as u64);
                return Ok(true);
            }
            DistStage::MCVValuesHeader => dist.stage = DistStage::MCVFrequenciesHeader,
            DistStage::MCVValuesItem(i) => {
                if let Some(val) = stats.mcv_values.get(i) {
                    dist.stage = DistStage::MCVValuesItem(i + 1);
                    return self.emit_value(val);
                }
                dist.stage = DistStage::MCVFrequenciesHeader;
            }
            DistStage::MCVFrequenciesHeader if !stats.mcv_frequencies.is_empty() => {
                dist.stage = DistStage::MCVFrequenciesItem(0);
                self.buf.put_f64s_header(
                    TAG_MCV_FREQUENCIES,
                    true,
                    stats.mcv_frequencies.len() as u64,
                );
                return Ok(true);
            }
            DistStage::MCVFrequenciesHeader => dist.stage = DistStage::Extensions,
            DistStage::MCVFrequenciesItem(i) if i < stats.mcv_frequencies.len() => {
                let end = (i + 8).min(stats.mcv_frequencies.len());
                dist.stage = DistStage::MCVFrequenciesItem(end);
                for freq in &stats.mcv_frequencies[i..end] {
                    self.buf.put_raw(&freq.to_bits().to_le_bytes());
                }
                return Ok(true);
            }
            DistStage::MCVFrequenciesItem(_) => dist.stage = DistStage::Extensions,
            DistStage::Extensions => {
                dist.stage = DistStage::LocalStats;
                self.put_distribution_extensions(stats);
                if !self.buf.is_empty() {
                    return Ok(true);
                }
            }
            DistStage::LocalStats => {
                dist.stage = DistStage::Correlation;
                if let Some(local) = stats.local_stats.as_deref().filter(|_| !is_local) {
                    *dist = Distribution::new(local, Some(stats));
                }
            }
            DistStage::Correlation => {
                // The child finishes before the parent emits fields whose
                // tags follow TAG_LOCAL_STATS. This field has its own chunk.
                self.distribution = dist.parent.map(|stats| Distribution {
                    stats,
                    parent: None,
                    stage: DistStage::Correlation,
                });
                if let Some(correlation) = stats.correlation {
                    self.buf.put_f32(TAG_CORRELATION, false, correlation);
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn next_chunk(&mut self) -> Result<bool, SQLError> {
        self.buf = TaggedBuf::new();
        self.buf_offset = 0;
        self.name = &[];
        self.name_offset = 0;
        loop {
            if self.distribution.is_some() {
                if self.next_distribution_chunk()? {
                    return Ok(true);
                }
                continue;
            }
            if let Some((name, stats)) = self.entries.next() {
                self.buf.put_count(name.len() as u64);
                self.name = name.as_bytes();
                self.distribution = Some(Distribution::new(stats, None));
                return Ok(true);
            }
            let Some((identity, index)) = self.indexes.as_mut().and_then(Iterator::next) else {
                return Ok(false);
            };
            self.buf.put_raw(identity);
            self.buf.put_raw(&index.rows.to_le_bytes());
            self.buf.put_raw(&[u8::from(index.btree.is_some())]);
            if let Some(tree) = index.btree {
                self.buf.put_raw(&tree.pages.to_le_bytes());
                self.buf.put_raw(&tree.levels.to_le_bytes());
                self.buf.put_raw(&tree.excluded.to_le_bytes());
            }
            self.buf.put_count(index.columns.len() as u64);
            self.entries = (self.column_entries)(&index.columns);
            return Ok(true);
        }
    }

    /// Empty buffers do not advance active input. Error and unwind permanently retire the cursor and release active traversal storage.
    pub fn read(&mut self, output: &mut [u8]) -> Result<usize, SQLError> {
        match self.state {
            State::Failed => return Err(invalid("retired reader")),
            State::Complete => return Ok(0),
            State::Active => {}
        }
        let mut advance = Advance {
            reader: self,
            succeeded: false,
        };
        let count = advance.reader.read_inner(output)?;
        advance.succeeded = true;
        Ok(count)
    }

    fn read_inner(&mut self, output: &mut [u8]) -> Result<usize, SQLError> {
        self.cancellation.check()?;
        let limit = output.len().min(16 * 1024);
        let mut written = 0;
        while written < limit {
            self.cancellation.check()?;
            if self.buf_offset < self.buf.len() {
                let bytes = self.buf.as_slice();
                let count = (bytes.len() - self.buf_offset)
                    .min(limit - written)
                    .min(4096);
                output[written..written + count]
                    .copy_from_slice(&bytes[self.buf_offset..self.buf_offset + count]);
                self.buf_offset += count;
                written += count;
            } else if self.name_offset < self.name.len() {
                let count = (self.name.len() - self.name_offset)
                    .min(limit - written)
                    .min(4096);
                output[written..written + count]
                    .copy_from_slice(&self.name[self.name_offset..self.name_offset + count]);
                self.name_offset += count;
                written += count;
            } else if let Some(value) = &mut self.value {
                let end = (written + 4096).min(limit);
                let count = value
                    .reader
                    .read(&mut output[written..end])
                    .map_err(value_error)?;
                written += count;
                if count == 0 {
                    self.value = None;
                }
            } else if !self.next_chunk()? {
                self.state = State::Complete;
                break;
            }
        }
        self.cancellation.check()?;
        Ok(written)
    }

    pub fn write_to(&mut self, writer: &mut dyn Write) -> Result<u64, SQLError> {
        let mut output = ImageOutput {
            writer,
            cancellation: self.cancellation,
            written: 0,
        };
        let mut advance = Advance {
            reader: self,
            succeeded: false,
        };
        let mut bytes = [0; 4096];
        loop {
            let count = advance.reader.read(&mut bytes)?;
            if count == 0 {
                advance.succeeded = true;
                return Ok(output.written);
            }
            output.bytes(&bytes[..count])?;
        }
    }
}

struct Advance<'a, 'source, I> {
    reader: &'a mut ColumnStatisticsImageReader<'source, I>,
    succeeded: bool,
}

impl<I> Drop for Advance<'_, '_, I> {
    fn drop(&mut self) {
        if !self.succeeded {
            self.reader.value = None;
            self.reader.distribution = None;
            self.reader.state = State::Failed;
        }
    }
}
