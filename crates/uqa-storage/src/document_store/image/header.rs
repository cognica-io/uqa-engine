//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The same tuple metadata travels in document images and prepared row writes.

use super::{invalid, DocumentMetadata, StorageBackendResult, TupleLocation, LOCATED_MAGIC, MAGIC};
use std::mem::size_of;
use uqa_core::{image_io::AsyncImageInput, TupleIdentifierBytes};

const PREFIX: usize = MAGIC.len() + 1;
const MAX_PAYLOAD: usize = size_of::<u32>() + size_of::<TupleIdentifierBytes>();

/// The versioned metadata prefix of an evaluated document, without its field map.
pub struct DocumentImageHeader {
    bytes: [u8; PREFIX + MAX_PAYLOAD],
    length: usize,
}

impl From<DocumentMetadata> for DocumentImageHeader {
    fn from(metadata: DocumentMetadata) -> Self {
        let location = metadata.tuple_location();
        let xmin = metadata.tuple_xmin();
        let mut header = Self {
            bytes: [0; PREFIX + MAX_PAYLOAD],
            length: PREFIX,
        };
        header.bytes[..MAGIC.len()].copy_from_slice(if location.is_some() {
            LOCATED_MAGIC
        } else {
            MAGIC
        });
        header.bytes[MAGIC.len()] = u8::from(xmin.is_some());
        if let Some(xmin) = xmin {
            header.append(&xmin.to_le_bytes());
        }
        if let Some(location) = location {
            header.append(&location.to_le_bytes());
        }
        header
    }
}

impl AsRef<[u8]> for DocumentImageHeader {
    fn as_ref(&self) -> &[u8] {
        &self.bytes[..self.length]
    }
}

impl DocumentImageHeader {
    fn append(&mut self, bytes: &[u8]) {
        let end = self.length + bytes.len();
        self.bytes[self.length..end].copy_from_slice(bytes);
        self.length = end;
    }

    /// Read one complete header from a spill field.
    pub fn decode(bytes: &[u8]) -> StorageBackendResult<DocumentMetadata> {
        let (metadata, trailing) = Self::split(bytes)?;
        if !trailing.is_empty() {
            return Err(invalid("invalid document image header width"));
        }
        Ok(metadata)
    }

    /// Read a header at the start of a stored record and return the remaining fields.
    pub fn split(bytes: &[u8]) -> StorageBackendResult<(DocumentMetadata, &[u8])> {
        let (prefix, payload) = bytes
            .split_first_chunk::<PREFIX>()
            .ok_or_else(|| invalid("truncated document image header"))?;
        let fields = HeaderFields::from_prefix(prefix)?;
        let (header, rest) = payload
            .split_at_checked(fields.width())
            .ok_or_else(|| invalid("invalid document image header width"))?;
        Ok((fields.decode(header)?, rest))
    }

    pub(super) async fn read(
        input: &mut AsyncImageInput<'_>,
    ) -> StorageBackendResult<DocumentMetadata> {
        let fields = HeaderFields::from_prefix(&input.array().await?)?;
        let mut buffer = [0; MAX_PAYLOAD];
        let payload = &mut buffer[..fields.width()];
        input.exact(payload).await?;
        fields.decode(payload)
    }
}

struct HeaderFields {
    xmin: bool,
    location: bool,
}

impl HeaderFields {
    fn from_prefix(prefix: &[u8; PREFIX]) -> StorageBackendResult<Self> {
        let location = &prefix[..MAGIC.len()] == LOCATED_MAGIC;
        if (!location && &prefix[..MAGIC.len()] != MAGIC) || prefix[MAGIC.len()] > 1 {
            return Err(invalid("document image version or metadata flag"));
        }
        Ok(Self {
            xmin: prefix[MAGIC.len()] != 0,
            location,
        })
    }

    fn width(&self) -> usize {
        usize::from(self.xmin) * size_of::<u32>()
            + usize::from(self.location) * size_of::<TupleIdentifierBytes>()
    }

    fn decode(&self, payload: &[u8]) -> StorageBackendResult<DocumentMetadata> {
        if payload.len() != self.width() {
            return Err(invalid("invalid document image header width"));
        }
        let (metadata, rest) = if self.xmin {
            let (xmin, rest) = payload.split_first_chunk().expect("validated header width");
            (
                DocumentMetadata::with_tuple_xmin(u32::from_le_bytes(*xmin)),
                rest,
            )
        } else {
            (DocumentMetadata::default(), payload)
        };
        if self.location {
            let bytes = rest.try_into().expect("validated location width");
            let location = TupleLocation::from_le_bytes(bytes)
                .ok_or_else(|| invalid("invalid document tuple location"))?;
            Ok(metadata.with_tuple_location(location))
        } else {
            Ok(metadata)
        }
    }
}
