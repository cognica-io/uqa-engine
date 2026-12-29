//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Extensible inline maintenance images preserve captured counters and sampled publication identity.

use super::StatisticsMaintenance;
use std::io::{Read, Write};
use uqa_core::{
    image_io::{
        decode_image,
        tagged::{
            read_bytes_exact, read_field_header, read_u32, read_u64, skip_unknown_field, TaggedBuf,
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

// One header and one u64 per field, including the length prefix for byte
// fields. The object identifier and two u32 fields also carry their payload.
const BUFFER_CAPACITY: usize = MAGIC.len()
    + size_of::<u64>()
    + TAG_COVERED_CHANGES as usize * (size_of::<[u8; 3]>() + size_of::<u64>())
    + size_of::<[u8; 16]>()
    + 2 * size_of::<u32>();

enum State {
    Active,
    Complete,
    Failed,
}

/// Stack-backed tagged output requires no payload allocation. Failure permanently retires the cursor; output must remain private until the enclosing image is complete.
pub struct StatisticsMaintenanceImageReader<'a> {
    buf: TaggedBuf<BUFFER_CAPACITY>,
    offset: usize,
    cancellation: &'a CancellationToken,
    state: State,
}

impl StatisticsMaintenance {
    /// Capture all inline fields without recomputing counters, clocks or analysis eligibility.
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
            + u64::from(self.relation_pages.is_some());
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
        Ok(StatisticsMaintenanceImageReader {
            buf,
            offset: 0,
            cancellation,
            state: State::Active,
        })
    }

    /// Read complete inline maintenance state without allocating or publishing it. The enclosing relation restore validates the table identity and statistics format.
    pub fn read_image(
        reader: &mut dyn Read,
        memory: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> ImageIoResult<Self> {
        decode_image(reader, memory, cancellation, async |input| {
            Self::read_image_from(input).await
        })
    }

    /// Resume inline fields within the caller's current byte/poll window; no partially decoded maintenance state is published.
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
        let slice = self.buf.as_slice();
        let count = output.len().min(slice.len() - self.offset);
        output[..count].copy_from_slice(&slice[self.offset..self.offset + count]);
        self.offset += count;
        self.state = if self.offset == slice.len() {
            State::Complete
        } else {
            State::Active
        };
        Ok(count)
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
        let slice = self.buf.as_slice();
        output.bytes(&slice[self.offset..])?;
        self.offset = slice.len();
        self.state = State::Complete;
        Ok(output.written)
    }
}
