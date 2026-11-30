//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Extensible memory image header retaining source identity and joint catalog allocation cut.

use crate::{
    image_io::{ImageRead, ImageReader},
    mvcc::DatabaseId,
    read_control::StorageReadControl,
    StorageBackendError, StorageBackendResult,
};
use std::io::Read;
use uqa_core::image_io::{
    decode_image,
    tagged::{read_bytes_exact, read_field_header, read_u64, skip_unknown_field, TaggedBuf},
    AsyncImageInput,
};

const MAGIC: &[u8; 8] = b"UQAMEM01";
const TAG_SOURCE: u16 = 1;
const TAG_CATALOG_OID_POSITION: u16 = 2;
/// Maximum encoded header byte length admitted before parsing.
pub(super) const MAX_HEADER_BYTES: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryImageHeader {
    pub source: DatabaseId,
    pub catalog_oid_position: Option<u64>,
}

impl MemoryImageHeader {
    pub fn image_reader(
        self,
        control: &StorageReadControl,
    ) -> StorageBackendResult<ImageReader<'static>> {
        control.check()?;
        if self.source.as_bytes() == [0; 16] {
            return Err(invalid());
        }
        let mut buf = TaggedBuf::<96>::new();
        buf.put_raw(MAGIC);
        let field_count = 1 + u64::from(self.catalog_oid_position.is_some());
        buf.put_count(field_count);
        buf.put_bytes(TAG_SOURCE, true, &self.source.as_bytes());
        if let Some(position) = self.catalog_oid_position {
            buf.put_u64(TAG_CATALOG_OID_POSITION, true, position);
        }
        ImageReader::new(Output { buf, offset: 0 }, control)
    }

    pub fn read_image(
        reader: &mut dyn Read,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        control.check()?;
        decode_image(
            reader,
            control.memory(),
            control.cancellation(),
            async |input| Self::read_from(input).await,
        )
    }

    async fn read_from(mut input: AsyncImageInput<'_>) -> StorageBackendResult<Self> {
        if &input.array::<8>().await? != MAGIC {
            return Err(invalid());
        }
        let count = input.count().await?;
        let mut previous = None;
        let mut source: Option<[u8; 16]> = None;
        let mut catalog_oid_position = None;
        for _ in 0..count {
            let header = read_field_header(&mut input, previous).await?;
            previous = Some(header.tag);
            match header.tag {
                TAG_SOURCE => {
                    let bytes = read_bytes_exact::<16>(&mut input, header).await?;
                    if bytes == [0; 16] {
                        return Err(invalid());
                    }
                    source = Some(bytes);
                }
                TAG_CATALOG_OID_POSITION => {
                    catalog_oid_position = Some(read_u64(&mut input, header).await?);
                }
                _ => skip_unknown_field(&mut input, header, 0).await?,
            }
        }
        input.end().await?;
        let source = source.ok_or_else(invalid)?;
        Ok(Self {
            source: DatabaseId::from_bytes(source),
            catalog_oid_position,
        })
    }
}

fn invalid() -> StorageBackendError {
    StorageBackendError::Other("invalid memory image header".into())
}

struct Output {
    buf: TaggedBuf<96>,
    offset: usize,
}

impl ImageRead for Output {
    fn read(&mut self, output: &mut [u8]) -> StorageBackendResult<usize> {
        let bytes = self.buf.as_slice();
        let count = output.len().min(bytes.len() - self.offset);
        output[..count].copy_from_slice(&bytes[self.offset..self.offset + count]);
        self.offset += count;
        Ok(count)
    }
}

#[cfg(test)]
mod tests;
