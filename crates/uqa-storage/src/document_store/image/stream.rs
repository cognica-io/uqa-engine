//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    value_error, DocumentMetadata, StorageBackendResult, StorageReadControl, LOCATED_MAGIC, MAGIC,
};
use crate::image_io::ImageRead;
use uqa_core::{value_image::ValueImageReader, TupleIdentifierBytes, Value};

const MAX_HEADER_BYTES: usize =
    MAGIC.len() + 1 + std::mem::size_of::<u32>() + std::mem::size_of::<TupleIdentifierBytes>();

pub(in crate::document_store) struct DocumentImageCursor<'a, 'control, I> {
    header: [u8; MAX_HEADER_BYTES],
    length: usize,
    position: usize,
    values: ValueImageReader<'a, 'control, I>,
    control: &'control StorageReadControl,
}

impl<'a, 'control, I: ExactSizeIterator<Item = (&'a str, &'a Value)>>
    DocumentImageCursor<'a, 'control, I>
{
    pub(in crate::document_store) fn new(
        fields: I,
        metadata: DocumentMetadata,
        control: &'control StorageReadControl,
    ) -> Self {
        let mut header = [0; MAX_HEADER_BYTES];
        let mut length = 0;
        let mut append = |bytes: &[u8]| {
            let end = length + bytes.len();
            header[length..end].copy_from_slice(bytes);
            length = end;
        };
        let location = metadata.tuple_location();
        append(if location.is_some() {
            LOCATED_MAGIC
        } else {
            MAGIC
        });
        let xmin = metadata.tuple_xmin();
        append(&[u8::from(xmin.is_some())]);
        if let Some(xmin) = xmin {
            append(&xmin.to_le_bytes());
        }
        if let Some(location) = location {
            append(&location.to_le_bytes());
        }
        Self {
            header,
            length,
            position: 0,
            values: ValueImageReader::from_fields(fields, control.memory(), control.cancellation()),
            control,
        }
    }

    pub(in crate::document_store) fn read(
        &mut self,
        output: &mut [u8],
    ) -> StorageBackendResult<usize> {
        self.control.check()?;
        let limit = output.len().min(16 * 1024);
        let header = (self.length - self.position).min(limit);
        output[..header].copy_from_slice(&self.header[self.position..self.position + header]);
        self.position += header;
        let values = self
            .values
            .read(&mut output[header..limit])
            .map_err(value_error)?;
        Ok(header + values)
    }
}

impl<'a, I: ExactSizeIterator<Item = (&'a str, &'a Value)> + Send> ImageRead
    for DocumentImageCursor<'a, '_, I>
{
    fn read(&mut self, output: &mut [u8]) -> StorageBackendResult<usize> {
        self.read(output)
    }
}
