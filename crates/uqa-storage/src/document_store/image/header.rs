//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The same tuple metadata travels in document images and prepared row writes.

use super::{
    invalid, DocumentMetadata, StorageBackendResult, TupleLocation, HEADER_MAGIC, LOCATED_MAGIC,
    MAGIC,
};
use crate::mvcc::TupleXmax;
use std::mem::size_of;
use uqa_core::{image_io::AsyncImageInput, TupleIdentifierBytes};

const PREFIX: usize = MAGIC.len() + 1;
const MAX_PAYLOAD: usize = 2 * size_of::<u32>()
    + size_of::<TupleIdentifierBytes>()
    + TupleXmax::ENCODED_LEN
    + size_of::<u16>();
const XMIN: u8 = 1;
const LOCATION: u8 = 1 << 1;
const COMMAND: u8 = 1 << 2;
const XMAX: u8 = 1 << 3;
const INDEX_ROOT: u8 = 1 << 4;

/// The versioned metadata prefix of an evaluated document, without its field map.
pub struct DocumentImageHeader {
    bytes: [u8; PREFIX + MAX_PAYLOAD],
    length: usize,
}

impl From<DocumentMetadata> for DocumentImageHeader {
    fn from(metadata: DocumentMetadata) -> Self {
        let location = metadata.tuple_location();
        let xmin = metadata.tuple_xmin();
        let command = metadata.tuple_command_id();
        let xmax = metadata.tuple_xmax();
        let mut header = Self {
            bytes: [0; PREFIX + MAX_PAYLOAD],
            length: PREFIX,
        };
        let mut flags = if xmin.is_some() { XMIN } else { 0 };
        let root = metadata.index_root_offset();
        let magic = if command.is_some() || xmax.is_some() || root.is_some() {
            flags |= u8::from(root.is_some()) * INDEX_ROOT;
            flags |= u8::from(command.is_some()) * COMMAND;
            flags |= u8::from(location.is_some()) * LOCATION;
            flags |= u8::from(xmax.is_some()) * XMAX;
            HEADER_MAGIC
        } else if location.is_some() {
            LOCATED_MAGIC
        } else {
            MAGIC
        };
        header.bytes[..MAGIC.len()].copy_from_slice(magic);
        header.bytes[MAGIC.len()] = flags;
        if let Some(xmin) = xmin {
            header.append(&xmin.to_le_bytes());
        }
        if let Some(location) = location {
            header.append(&location.to_le_bytes());
        }
        if let Some(root) = root {
            header.append(&root.to_le_bytes());
        }
        if let Some(xmax) = xmax {
            header.append(&xmax.to_le_bytes());
        }
        if let Some(command) = command {
            header.append(&command.to_le_bytes());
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

struct HeaderFields(u8);

impl HeaderFields {
    fn from_prefix(prefix: &[u8; PREFIX]) -> StorageBackendResult<Self> {
        let flags = prefix[MAGIC.len()];
        if &prefix[..MAGIC.len()] == HEADER_MAGIC
            && flags & (COMMAND | XMAX | INDEX_ROOT) != 0
            && flags & !(XMIN | LOCATION | COMMAND | XMAX | INDEX_ROOT) == 0
        {
            return Ok(Self(flags));
        }
        let location = &prefix[..MAGIC.len()] == LOCATED_MAGIC;
        if (!location && &prefix[..MAGIC.len()] != MAGIC) || flags & !XMIN != 0 {
            return Err(invalid("document image version or metadata flag"));
        }
        Ok(Self(flags | (u8::from(location) * LOCATION)))
    }

    const fn has(&self, field: u8) -> bool {
        self.0 & field != 0
    }

    fn width(&self) -> usize {
        (usize::from(self.has(XMIN)) + usize::from(self.has(COMMAND))) * size_of::<u32>()
            + usize::from(self.has(LOCATION)) * size_of::<TupleIdentifierBytes>()
            + usize::from(self.has(INDEX_ROOT)) * size_of::<u16>()
            + usize::from(self.has(XMAX)) * TupleXmax::ENCODED_LEN
    }

    fn decode(&self, payload: &[u8]) -> StorageBackendResult<DocumentMetadata> {
        if payload.len() != self.width() {
            return Err(invalid("invalid document image header width"));
        }
        let (metadata, rest) = if self.has(XMIN) {
            let (xmin, rest) = payload.split_first_chunk().expect("validated header width");
            (
                DocumentMetadata::with_tuple_xmin(u32::from_le_bytes(*xmin)),
                rest,
            )
        } else {
            (DocumentMetadata::default(), payload)
        };
        let (metadata, rest) = if self.has(LOCATION) {
            let (bytes, rest) = rest.split_first_chunk().expect("validated location width");
            let location = TupleLocation::from_le_bytes(*bytes)
                .ok_or_else(|| invalid("invalid document tuple location"))?;
            (metadata.with_tuple_location(location), rest)
        } else {
            (metadata, rest)
        };
        let (metadata, rest) = if self.has(INDEX_ROOT) {
            let (offset, rest) = rest
                .split_first_chunk()
                .expect("validated index root width");
            (
                metadata.with_index_root_offset(u16::from_le_bytes(*offset))?,
                rest,
            )
        } else {
            (metadata, rest)
        };
        let (metadata, rest) = if self.has(XMAX) {
            let (xmax, rest) =
                TupleXmax::split(rest).map_err(crate::mvcc::VersionError::into_storage_error)?;
            (
                DocumentMetadata {
                    xmax: Some(xmax),
                    ..metadata
                },
                rest,
            )
        } else {
            (metadata, rest)
        };
        if self.has(COMMAND) {
            let command = u32::from_le_bytes(rest.try_into().expect("validated command width"));
            return Ok(metadata.with_tuple_command_id(command));
        }
        Ok(metadata)
    }
}
