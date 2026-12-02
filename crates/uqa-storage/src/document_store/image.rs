//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Evaluated document images preserve fields and private tuple metadata separately.

use std::io::{Read, Write};

use super::{DocumentMetadata, StoredDocument, TupleLocation};
use crate::{read_control::StorageReadControl, StorageBackendError, StorageBackendResult};
use uqa_core::{
    image_io::{decode_image, AsyncImageInput, ImageDecoder},
    memory::Budgeted,
    value_image::{ValueImageError, ValueImageInput},
    Value,
};

const MAGIC: &[u8; 8] = b"UQADOC01";
const LOCATED_MAGIC: &[u8; 8] = b"UQADOC02";

mod stream;
pub(super) use stream::DocumentImageCursor;

pub(super) fn write<'a>(
    fields: impl ExactSizeIterator<Item = (&'a str, &'a Value)>,
    metadata: DocumentMetadata,
    output: &mut dyn Write,
    control: &StorageReadControl,
) -> StorageBackendResult<u64> {
    let mut reader = DocumentImageCursor::new(fields, metadata, control);
    let mut buffer = [0; 16 * 1024];
    let mut writer = crate::image_io::ImageOutput {
        writer: output,
        control,
        written: 0,
    };
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            return Ok(writer.written);
        }
        writer.bytes(&buffer[..count])?;
    }
}

/// Decode exactly one versioned tuple, leaving following input to its enclosing image. The result owns its complete decoded field allowance. Document identity belongs to the enclosing image address; no SQL, analyzer or callback is invoked here.
pub fn read_document_image(
    input: &mut dyn Read,
    control: &StorageReadControl,
) -> StorageBackendResult<Budgeted<StoredDocument>> {
    control.check()?;
    decode_image(
        input,
        control.memory(),
        control.cancellation(),
        async |mut input| read_document_image_from(&mut input).await,
    )
}

/// Retain incomplete tuple fields on the original allowance. Like `read_document_image`, completion leaves following bytes to the enclosing image.
pub fn document_image_input(
    control: &StorageReadControl,
) -> StorageBackendResult<ImageDecoder<Budgeted<StoredDocument>, StorageBackendError>> {
    Ok(ImageDecoder::new(
        control.memory(),
        control.cancellation(),
        |mut reader| async move { read_document_image_from(&mut reader.input()).await },
    )?)
}

/// Decode one native tuple on the enclosing continuation without a second read buffer or a second grammar.
pub async fn read_document_image_from(
    input: &mut AsyncImageInput<'_>,
) -> StorageBackendResult<Budgeted<StoredDocument>> {
    let header = input.array::<9>().await?;
    let located = &header[..8] == LOCATED_MAGIC;
    if (!located && &header[..8] != MAGIC) || header[8] > 1 {
        return Err(invalid("document image version or metadata flag"));
    }
    let mut metadata = if header[8] == 1 {
        let xmin = input.array().await?;
        DocumentMetadata::with_tuple_xmin(u32::from_le_bytes(xmin))
    } else {
        DocumentMetadata::default()
    };
    if located {
        let location = TupleLocation::from_le_bytes(input.array().await?)
            .ok_or_else(|| invalid("invalid document tuple location"))?;
        metadata = metadata.with_tuple_location(location);
    }
    let value = ValueImageInput::read_from(input)
        .await
        .map_err(value_error)?;
    input.cancellation.check()?;
    let (value, memory) = value.into_parts();
    let Value::Map(fields) = value else {
        return Err(invalid("document image fields are not a map"));
    };
    Ok(Budgeted::new(
        StoredDocument::with_metadata(fields, metadata),
        memory,
    ))
}

/// Decode a standalone tuple image, requiring exact input consumption.
pub fn decode_document_image(
    mut input: &[u8],
    control: &StorageReadControl,
) -> StorageBackendResult<Budgeted<StoredDocument>> {
    let document = read_document_image(&mut input, control)?;
    if !input.is_empty() {
        return Err(invalid("trailing document image bytes"));
    }
    Ok(document)
}

fn invalid(reason: &'static str) -> StorageBackendError {
    StorageBackendError::Other(reason.into())
}

fn value_error(error: ValueImageError) -> StorageBackendError {
    match error {
        ValueImageError::Memory(error) => StorageBackendError::Memory(error),
        ValueImageError::Cancelled(error) => StorageBackendError::Cancelled(error),
        error => StorageBackendError::backend("document value image", error),
    }
}

#[cfg(test)]
mod tests;
