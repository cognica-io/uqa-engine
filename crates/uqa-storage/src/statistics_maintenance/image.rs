//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Extensible maintenance images preserve captured counters and sampled publication identity.

use super::{AttributeBytes, StatisticsMaintenance};
use std::io::{Read, Write};
use uqa_core::{
    image_io::{
        decode_image,
        tagged::{
            expect_wire, read_bytes_exact, read_field_header, read_u32, read_u64,
            skip_unknown_field, TaggedBuf, WireType,
        },
        AsyncImageInput, ImageDecoder, ImageIoError, ImageIoResult, ImageOutput,
    },
    memory::MemoryBudget,
    CancellationToken,
};

#[cfg(test)]
mod tests;

const MAGIC: [u8; 8] = *b"UQASMT01";

const TAG_OBJECT_ID: u16 = 1;
const TAG_GENERATION: u16 = 2;
const TAG_CHANGES: u16 = 3;
const TAG_DIRTY_SINCE_MS: u16 = 4;
const TAG_ANALYZED_ROWS: u16 = 5;
const TAG_STATISTICS_FORMAT: u16 = 6;
const TAG_ANALYZED_AT: u16 = 7;
const TAG_ANALYSIS_GENERATION: u16 = 8;
const TAG_RELATION_ROWS: u16 = 9;
const TAG_RELATION_PAGES: u16 = 10;
const TAG_COVERED_CHANGES: u16 = 11;
const TAG_VISIBLE_PAGES: u16 = 12;
const TAG_VISIBLE_AT_CHANGES: u16 = 13;
const TAG_HEAP_WRITES: u16 = 14;
const TAG_SAMPLED_WRITES: u16 = 15;
const TAG_TAIL_FREE: u16 = 16;
const TAG_ATTRIBUTE_BYTES: u16 = 17;

// One header and one u64 per field, including the length prefix for byte
// fields. The object identifier and each u32 also carry their payload.
const U32_FIELDS: &[u16] = &[
    TAG_STATISTICS_FORMAT,
    TAG_RELATION_PAGES,
    TAG_VISIBLE_PAGES,
    TAG_TAIL_FREE,
];
const BUFFER_CAPACITY: usize = MAGIC.len()
    + size_of::<u64>()
    + TAG_ATTRIBUTE_BYTES as usize * (size_of::<[u8; 3]>() + size_of::<u64>())
    + size_of::<[u8; 16]>()
    + U32_FIELDS.len() * size_of::<u32>();

enum State {
    Active,
    Complete,
    Failed,
}

/// Tagged output shares the captured counters without allocating a second buffer. Failure permanently retires the cursor; output must remain private until the enclosing image is complete.
pub struct StatisticsMaintenanceImageReader<'a> {
    buf: TaggedBuf<BUFFER_CAPACITY>,
    offset: usize,
    attribute_bytes: AttributeBytes,
    cancellation: &'a CancellationToken,
    state: State,
}

impl StatisticsMaintenance {
    /// Capture counters and share physical measurements without recomputing counters, clocks or analysis eligibility.
    pub fn image_reader<'a>(
        &self,
        cancellation: &'a CancellationToken,
    ) -> ImageIoResult<StatisticsMaintenanceImageReader<'a>> {
        cancellation.check()?;
        let field_count = 5u64
            + u64::from(self.object_id.is_some())
            + u64::from(self.analyzed_rows.is_some())
            + u64::from(self.analyzed_at.is_some())
            + u64::from(self.analysis_generation.is_some())
            + u64::from(self.relation_rows.is_some())
            + u64::from(self.relation_pages.is_some())
            + u64::from(self.visible_pages.is_some())
            + u64::from(self.visible_at_changes.is_some())
            + u64::from(self.heap_writes != 0)
            + u64::from(self.sampled_writes != 0)
            + u64::from(self.tail_free.is_some())
            + u64::from(!self.attribute_bytes.values().is_empty());
        let mut buf = TaggedBuf::<BUFFER_CAPACITY>::new();
        buf.put_raw(&MAGIC);
        buf.put_count(field_count);
        if let Some(object_id) = &self.object_id {
            buf.put_bytes(TAG_OBJECT_ID, true, object_id);
        }
        buf.put_u64(TAG_GENERATION, true, self.generation);
        buf.put_u64(TAG_CHANGES, true, self.changes);
        buf.put_u64(TAG_DIRTY_SINCE_MS, true, self.dirty_since_ms);
        if let Some(analyzed_rows) = self.analyzed_rows {
            buf.put_u64(TAG_ANALYZED_ROWS, true, analyzed_rows);
        }
        buf.put_u32(TAG_STATISTICS_FORMAT, true, self.statistics_format);
        if let Some(analyzed_at) = self.analyzed_at {
            buf.put_u64(TAG_ANALYZED_AT, true, analyzed_at);
        }
        if let Some(analysis_generation) = self.analysis_generation {
            buf.put_u64(TAG_ANALYSIS_GENERATION, true, analysis_generation);
        }
        if let Some(relation_rows) = self.relation_rows {
            buf.put_u64(TAG_RELATION_ROWS, false, relation_rows);
        }
        if let Some(pages) = self.relation_pages {
            buf.put_u32(TAG_RELATION_PAGES, false, pages);
        }
        buf.put_u64(TAG_COVERED_CHANGES, true, self.covered_changes);
        if let Some(pages) = self.visible_pages {
            buf.put_u32(TAG_VISIBLE_PAGES, false, pages);
        }
        if let Some(changes) = self.visible_at_changes {
            buf.put_u64(TAG_VISIBLE_AT_CHANGES, false, changes);
        }
        if self.heap_writes != 0 {
            buf.put_u64(TAG_HEAP_WRITES, false, self.heap_writes);
        }
        if self.sampled_writes != 0 {
            buf.put_u64(TAG_SAMPLED_WRITES, false, self.sampled_writes);
        }
        if let Some(free) = self.tail_free {
            buf.put_u32(TAG_TAIL_FREE, false, free);
        }
        let attributes = self.attribute_bytes.values();
        if !attributes.is_empty() {
            buf.put_header(TAG_ATTRIBUTE_BYTES, true, WireType::Bytes);
            buf.put_count(std::mem::size_of_val(attributes) as u64);
        }
        Ok(StatisticsMaintenanceImageReader {
            buf,
            attribute_bytes: self.attribute_bytes.clone(),
            offset: 0,
            cancellation,
            state: State::Active,
        })
    }

    /// Read maintenance state and admit any variable-width counters before publication. The enclosing relation restore validates the table identity and statistics format.
    pub fn read_image(
        reader: &mut dyn Read,
        memory: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> ImageIoResult<Self> {
        decode_image(reader, memory, cancellation, async |input| {
            Self::read_image_from(input).await
        })
    }

    /// Resume fields within the caller's current byte/poll window; no partially decoded maintenance state is published.
    pub fn image_input(
        memory: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> ImageIoResult<ImageDecoder<Self>> {
        ImageDecoder::new(memory, cancellation, |mut reader| async move {
            Self::read_image_from(reader.input()).await
        })
    }

    async fn read_image_from(mut input: AsyncImageInput<'_>) -> ImageIoResult<Self> {
        if input.array::<8>().await? != MAGIC {
            return Err(ImageIoError::Invalid);
        }
        let field_count = u64::from_le_bytes(input.array().await?);
        let mut previous_tag = None;
        let mut object_id = None;
        let mut generation = None;
        let mut changes = None;
        let mut dirty_since_ms = None;
        let mut analyzed_rows = None;
        let mut statistics_format = None;
        let mut analyzed_at = None;
        let mut analysis_generation = None;
        let mut relation_rows = None;
        let mut relation_pages = None;
        let mut covered_changes = 0;
        let mut visible_pages = None;
        let mut visible_at_changes = None;
        let mut attribute_bytes = AttributeBytes::default();
        let mut heap_writes = 0;
        let mut sampled_writes = 0;
        let mut tail_free = None;
        for _ in 0..field_count {
            let header = read_field_header(&mut input, previous_tag).await?;
            previous_tag = Some(header.tag);
            match header.tag {
                TAG_OBJECT_ID => {
                    object_id = Some(read_bytes_exact::<16>(&mut input, header).await?);
                }
                TAG_GENERATION => generation = Some(read_u64(&mut input, header).await?),
                TAG_CHANGES => changes = Some(read_u64(&mut input, header).await?),
                TAG_DIRTY_SINCE_MS => dirty_since_ms = Some(read_u64(&mut input, header).await?),
                TAG_ANALYZED_ROWS => analyzed_rows = Some(read_u64(&mut input, header).await?),
                TAG_STATISTICS_FORMAT => {
                    statistics_format = Some(read_u32(&mut input, header).await?);
                }
                TAG_ANALYZED_AT => analyzed_at = Some(read_u64(&mut input, header).await?),
                TAG_ANALYSIS_GENERATION => {
                    analysis_generation = Some(read_u64(&mut input, header).await?);
                }
                TAG_RELATION_ROWS => relation_rows = Some(read_u64(&mut input, header).await?),
                TAG_RELATION_PAGES => relation_pages = Some(read_u32(&mut input, header).await?),
                TAG_COVERED_CHANGES => covered_changes = read_u64(&mut input, header).await?,
                TAG_VISIBLE_PAGES => visible_pages = Some(read_u32(&mut input, header).await?),
                TAG_VISIBLE_AT_CHANGES => {
                    visible_at_changes = Some(read_u64(&mut input, header).await?);
                }
                TAG_HEAP_WRITES => heap_writes = read_u64(&mut input, header).await?,
                TAG_SAMPLED_WRITES => sampled_writes = read_u64(&mut input, header).await?,
                TAG_TAIL_FREE => tail_free = Some(read_u32(&mut input, header).await?),
                TAG_ATTRIBUTE_BYTES => {
                    expect_wire(header, WireType::Bytes)?;
                    let len = u64::from_le_bytes(input.array().await?);
                    let slot = size_of::<u64>() as u64;
                    if len % slot != 0 || len / slot > AttributeBytes::MAX_LEN as u64 {
                        return Err(ImageIoError::Invalid);
                    }
                    let mut sizes = uqa_core::memory::BudgetedVec::new(input.memory);
                    for _ in 0..len / slot {
                        sizes.push(u64::from_le_bytes(input.array().await?))?;
                    }
                    attribute_bytes = AttributeBytes::captured(sizes)?;
                }
                _ => skip_unknown_field(&mut input, header, 0).await?,
            }
        }
        input.end().await?;
        let (Some(generation), Some(changes), Some(dirty_since_ms), Some(statistics_format)) =
            (generation, changes, dirty_since_ms, statistics_format)
        else {
            return Err(ImageIoError::Invalid);
        };
        Ok(Self {
            object_id,
            generation,
            changes,
            dirty_since_ms,
            analyzed_rows,
            statistics_format,
            analyzed_at,
            analysis_generation,
            relation_rows,
            relation_pages,
            covered_changes,
            visible_pages,
            visible_at_changes,
            heap_writes,
            sampled_writes,
            tail_free,
            attribute_bytes,
        })
    }
}

impl StatisticsMaintenanceImageReader<'_> {
    pub fn read(&mut self, output: &mut [u8]) -> ImageIoResult<usize> {
        match std::mem::replace(&mut self.state, State::Failed) {
            State::Failed => return Err(ImageIoError::Invalid),
            State::Complete => {
                self.state = State::Complete;
                return Ok(0);
            }
            State::Active => {}
        }
        self.cancellation.check()?;
        let count = self.fill(output);
        self.state = if self.remaining() == 0 {
            State::Complete
        } else {
            State::Active
        };
        Ok(count)
    }

    fn remaining(&self) -> usize {
        self.buf.len() + std::mem::size_of_val(self.attribute_bytes.values()) - self.offset
    }

    fn fill(&mut self, output: &mut [u8]) -> usize {
        let len = self.remaining().min(output.len());
        let mut rest = &mut output[..len];
        if self.offset < self.buf.len() {
            let prefix = &self.buf.as_slice()[self.offset..];
            let n = rest.len().min(prefix.len());
            rest[..n].copy_from_slice(&prefix[..n]);
            self.offset += n;
            rest = &mut rest[n..];
        }
        while !rest.is_empty() {
            let offset = self.offset - self.buf.len();
            let bytes = self.attribute_bytes.values()[offset / size_of::<u64>()].to_le_bytes();
            let suffix = &bytes[offset % bytes.len()..];
            let n = rest.len().min(suffix.len());
            rest[..n].copy_from_slice(&suffix[..n]);
            rest = &mut rest[n..];
            self.offset += n;
        }
        len
    }

    pub fn write_to(&mut self, writer: &mut dyn Write) -> ImageIoResult<u64> {
        match self.state {
            State::Failed => return Err(ImageIoError::Invalid),
            State::Complete => return Ok(0),
            State::Active => {}
        }
        self.state = State::Failed;
        let mut output = ImageOutput {
            writer,
            cancellation: self.cancellation,
            written: 0,
        };
        let mut window = [0; BUFFER_CAPACITY];
        while self.remaining() != 0 {
            let n = self.fill(&mut window);
            output.bytes(&window[..n])?;
        }
        self.state = State::Complete;
        Ok(output.written)
    }
}
