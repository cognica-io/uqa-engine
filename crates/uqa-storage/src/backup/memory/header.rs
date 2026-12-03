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
    AsyncImageInput, ImageFieldLayout,
};

const MAGIC: &[u8; 8] = b"UQAMEM01";
const TAG_SOURCE: u16 = 1;
const TAG_CATALOG_OID_POSITION: u16 = 2;
const TAG_NAMESPACE_TUPLE_END: u16 = 3;
/// Maximum encoded header byte length admitted before parsing.
pub(super) const MAX_HEADER_BYTES: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryImageHeader {
    pub source: DatabaseId,
    pub catalog_oid_position: Option<u64>,
    pub namespace_tuple_end: Option<crate::TupleLocation>,
}

impl MemoryImageHeader {
    pub fn image_reader(
        self,
        control: &StorageReadControl,
    ) -> StorageBackendResult<ImageReader<'static>> {
        control.check()?;
        if self.source.as_bytes() == [0; 16]
            || self.namespace_tuple_end.is_some_and(|end| end.block() == 0)
        {
            return Err(invalid());
        }
        let mut buf = TaggedBuf::<96>::new();
        buf.put_raw(MAGIC);
        let field_count = 1
            + u64::from(self.catalog_oid_position.is_some())
            + u64::from(self.namespace_tuple_end.is_some());
        buf.put_count(field_count);
        buf.put_bytes(TAG_SOURCE, true, &self.source.as_bytes());
        if let Some(position) = self.catalog_oid_position {
            buf.put_u64(TAG_CATALOG_OID_POSITION, true, position);
        }
        if let Some(end) = self.namespace_tuple_end {
            buf.put_bytes(TAG_NAMESPACE_TUPLE_END, true, &end.to_le_bytes());
        }
        ImageReader::new(Output { buf, offset: 0 }, control)
    }

    pub fn read_image(
        reader: &mut dyn Read,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        Self::read_layout(reader, control).map(|(header, _)| header)
    }

    pub(super) fn read_layout(
        reader: &mut dyn Read,
        control: &StorageReadControl,
    ) -> StorageBackendResult<(Self, ImageFieldLayout)> {
        control.check()?;
        let mut bounded = BoundedHeaderRead {
            inner: reader,
            remaining: MAX_HEADER_BYTES,
            exceeded: false,
        };
        let result = decode_image(
            &mut bounded,
            control.memory(),
            control.cancellation(),
            async |mut input| {
                let (header, layout) = match &input.array::<8>().await? {
                    b"UQAMEM02" => {
                        let source = DatabaseId::from_bytes(input.array().await?);
                        let catalog_oid_position =
                            input.padded_optional().await?.map(u64::from_le_bytes);
                        (
                            Self {
                                source,
                                catalog_oid_position,
                                namespace_tuple_end: None,
                            },
                            ImageFieldLayout::Positional,
                        )
                    }
                    magic if magic == MAGIC => (
                        Self::read_tagged(&mut input).await?,
                        ImageFieldLayout::Tagged,
                    ),
                    _ => return Err(invalid()),
                };
                input.end().await?;
                if header.source.as_bytes() == [0; 16] {
                    return Err(invalid());
                }
                Ok((header, layout))
            },
        );
        if bounded.exceeded {
            return Err(invalid());
        }
        result
    }

    async fn read_tagged(input: &mut AsyncImageInput<'_>) -> StorageBackendResult<Self> {
        let count = input.count().await?;
        let mut previous = None;
        let mut source: Option<[u8; 16]> = None;
        let mut catalog_oid_position = None;
        let mut namespace_tuple_end = None;
        for _ in 0..count {
            let header = read_field_header(input, previous).await?;
            previous = Some(header.tag);
            match header.tag {
                TAG_SOURCE => {
                    source = Some(read_bytes_exact::<16>(input, header).await?);
                }
                TAG_CATALOG_OID_POSITION => {
                    catalog_oid_position = Some(read_u64(input, header).await?);
                }
                TAG_NAMESPACE_TUPLE_END => {
                    let bytes = read_bytes_exact::<6>(input, header).await?;
                    namespace_tuple_end = Some(
                        crate::TupleLocation::from_le_bytes(bytes)
                            .filter(|location| location.block() != 0)
                            .ok_or_else(invalid)?,
                    );
                }
                _ => skip_unknown_field(input, header, 0).await?,
            }
        }
        Ok(Self {
            source: DatabaseId::from_bytes(source.ok_or_else(invalid)?),
            catalog_oid_position,
            namespace_tuple_end,
        })
    }
}

fn invalid() -> StorageBackendError {
    StorageBackendError::Other("invalid memory image header".into())
}

struct BoundedHeaderRead<'a> {
    inner: &'a mut dyn Read,
    remaining: u64,
    exceeded: bool,
}

impl Read for BoundedHeaderRead<'_> {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let mut probe = [0u8; 1];
            return match self.inner.read(&mut probe) {
                Ok(0) => Ok(0),
                Ok(_) => {
                    self.exceeded = true;
                    Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "memory image header exceeds maximum size",
                    ))
                }
                Err(error) => Err(error),
            };
        }
        let max = usize::try_from(self.remaining)
            .unwrap_or(usize::MAX)
            .min(output.len());
        let count = self.inner.read(&mut output[..max])?;
        self.remaining -= count as u64;
        Ok(count)
    }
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
