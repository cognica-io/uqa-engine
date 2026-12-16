//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Original catalog keys and encoded values move through admitted native owners without interpretation.

use super::{compare_bytes, CapturedCatalog, CatalogItem, EncodedCatalog};
use crate::{
    image_io::{ImageRead, ImageReader},
    read_control::StorageReadControl,
    StorageBackendError, StorageBackendResult,
};
use std::{cmp::Ordering, io::Read, ops::Bound};
use uqa_core::{
    image_io::{decode_image, AsyncImageInput, ImageDecoder},
    memory::{Budgeted, MemoryBudget},
};

fn invalid() -> StorageBackendError {
    StorageBackendError::Other("invalid encoded catalog image".into())
}

impl<const SIGNATURE: u64, T: CatalogItem> EncodedCatalog<SIGNATURE, T> {
    /// Build a private native catalog and transfer each decoded key/value lease into its entry. Clones and retained roots keep the allowance until the final owner retires.
    pub fn read_image(
        reader: &mut dyn Read,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        decode_image(
            reader,
            control.memory(),
            control.cancellation(),
            async |input| Self::decode(input, control.memory()).await,
        )
    }

    /// Retain opaque keys and values across independent source-byte and continuation-poll windows, preserving their input allowance for later destination mutation.
    pub fn image_input(
        control: &StorageReadControl,
        mutations: &MemoryBudget,
    ) -> StorageBackendResult<ImageDecoder<Self, StorageBackendError>> {
        let mutations = mutations.clone();
        Ok(ImageDecoder::new(
            control.memory(),
            control.cancellation(),
            |mut reader| async move { Self::decode(reader.input(), &mutations).await },
        )?)
    }

    async fn decode(
        mut input: AsyncImageInput<'_>,
        mutations: &MemoryBudget,
    ) -> StorageBackendResult<Self> {
        if input.array::<8>().await? != SIGNATURE.to_le_bytes() {
            return Err(invalid());
        }
        let count = input.count().await?;
        let mut result = Self::new(input.memory);
        for _ in 0..count {
            input.checkpoint().await?;
            let name = T::read(&mut input).await?;
            if let Some((previous, _)) = result.values.last_before::<T::Lookup>(Bound::Unbounded) {
                if compare_bytes(previous.as_ref(), (*name).as_ref(), &mut input).await?
                    != Ordering::Less
                {
                    return Err(invalid());
                }
            }
            let encoded = T::read(&mut input).await?;
            T::validate(&name, &encoded)?;
            let (name, mut memory) = name.into_parts();
            let (encoded, encoded_memory) = encoded.into_parts();
            memory.absorb(encoded_memory);
            let encoded = Budgeted::new(encoded, memory);
            result = result
                .insert_restored_from(name, encoded, &mut input)
                .await?;
        }
        input.end().await?;
        Ok(result.into_mutation_budget(mutations))
    }
}

impl<const SIGNATURE: u64, T: CatalogItem> CapturedCatalog<SIGNATURE, T> {
    /// Initialize fixed cursor state without scanning or copying the selected values.
    pub fn image_reader<'a>(
        &'a self,
        control: &'a StorageReadControl,
    ) -> StorageBackendResult<ImageReader<'a>> {
        control.check()?;
        let mut header = [0; 16];
        header[..8].copy_from_slice(&SIGNATURE.to_le_bytes());
        header[8..].copy_from_slice(&(self.len() as u64).to_le_bytes());
        ImageReader::new(
            CatalogImage {
                entries: self
                    .iter()
                    .map(|(key, value)| (key.as_ref(), value.as_ref())),
                header,
                header_length: 16,
                offset: 0,
                payload: &[],
                pending: None,
                control,
            },
            control,
        )
    }
}

struct CatalogImage<'a, I> {
    entries: I,
    header: [u8; 16],
    header_length: usize,
    offset: usize,
    payload: &'a [u8],
    pending: Option<&'a [u8]>,
    control: &'a StorageReadControl,
}

impl<'a, I: Iterator<Item = (&'a [u8], &'a [u8])> + Send> ImageRead for CatalogImage<'a, I> {
    fn read(&mut self, output: &mut [u8]) -> StorageBackendResult<usize> {
        let mut written = 0;
        while written < output.len() {
            self.control.check()?;
            let bytes = if self.offset < self.header_length {
                &self.header[self.offset..self.header_length]
            } else {
                &self.payload[self.offset - self.header_length..]
            };
            if bytes.is_empty() {
                let value = if let Some(value) = self.pending.take() {
                    value
                } else {
                    let Some((name, value)) = self.entries.next() else {
                        break;
                    };
                    self.pending = Some(value);
                    name
                };
                self.header[..8].copy_from_slice(&(value.len() as u64).to_le_bytes());
                self.header_length = 8;
                self.offset = 0;
                self.payload = value;
                continue;
            }
            let count = bytes.len().min(output.len() - written).min(4096);
            output[written..written + count].copy_from_slice(&bytes[..count]);
            self.offset += count;
            written += count;
        }
        Ok(written)
    }
}
