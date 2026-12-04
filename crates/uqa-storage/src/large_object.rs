//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Sparse large object contents in one document store per object. The caller supplies its read snapshot or write transaction.

use crate::{
    read_control::StorageReadControl, DocumentStore, StorageBackendError, StorageBackendResult,
};

mod memory;
pub use memory::{page_image_input, CapturedLargeObjectPages, MemoryLargeObjectPages};
mod rows;
pub use rows::{page_number, visit_pages};

/// `PostgreSQL` uses a quarter of its standard 8 KiB database block for a large object page.
pub const PAGE_BYTES: usize = 2048;
pub const MAX_BYTES: i64 = i32::MAX as i64 * PAGE_BYTES as i64;

#[derive(Debug, thiserror::Error)]
pub enum LargeObjectError {
    #[error("invalid large object seek target: {0}")]
    Seek(i64),
    #[error("invalid large object write request size: {0}")]
    Write(usize),
    #[error("invalid large object truncation target: {0}")]
    Truncate(i64),
    #[error(transparent)]
    Storage(#[from] StorageBackendError),
}

pub enum PageChange<'a> {
    Write(i64, &'a [u8]),
    Truncate(i64),
    Clear,
}

/// The page loop reads each page before changing it and visits each selected page once in order.
trait PageTarget {
    fn source(&self) -> &dyn DocumentStore;
    fn put(
        &mut self,
        number: u32,
        bytes: &[u8],
        control: &StorageReadControl,
    ) -> StorageBackendResult<()>;
    fn remove_after(
        &mut self,
        number: u32,
        control: &StorageReadControl,
    ) -> StorageBackendResult<()>;
    fn clear(&mut self) -> StorageBackendResult<()>;
}

struct LivePages<'a>(&'a mut dyn DocumentStore);

impl PageTarget for LivePages<'_> {
    fn source(&self) -> &dyn DocumentStore {
        self.0
    }
    fn put(
        &mut self,
        number: u32,
        bytes: &[u8],
        control: &StorageReadControl,
    ) -> StorageBackendResult<()> {
        rows::put_page(self.0, number, bytes, control)
    }
    fn remove_after(
        &mut self,
        number: u32,
        control: &StorageReadControl,
    ) -> StorageBackendResult<()> {
        rows::remove_pages_after(self.0, number, control)
    }
    fn clear(&mut self) -> StorageBackendResult<()> {
        self.0.clear()
    }
}

impl PageChange<'_> {
    pub fn apply(
        self,
        store: &mut dyn DocumentStore,
        control: &StorageReadControl,
    ) -> Result<(), LargeObjectError> {
        self.apply_to(&mut LivePages(store), control)
    }

    fn apply_to(
        self,
        target: &mut impl PageTarget,
        control: &StorageReadControl,
    ) -> Result<(), LargeObjectError> {
        control.check()?;
        match self {
            Self::Write(offset, bytes) => write_pages(target, offset, bytes, control),
            Self::Truncate(length) => truncate_pages(target, length, control),
            Self::Clear => Ok(target.clear()?),
        }
    }
}

fn page_end(number: u32, bytes: usize) -> StorageBackendResult<i64> {
    if bytes <= PAGE_BYTES {
        let end = i64::from(number) * PAGE_BYTES as i64 + bytes as i64;
        if end <= MAX_BYTES {
            return Ok(end);
        }
    }
    Err(StorageBackendError::Other(format!(
        "invalid large object page {number} with {bytes} bytes"
    )))
}

pub fn size(store: &dyn DocumentStore, control: &StorageReadControl) -> StorageBackendResult<i64> {
    control.check()?;
    let id = store.max_doc_id()?;
    if id == 0 {
        return Ok(0);
    }
    let number = rows::page_number(id)?;
    let mut end = None;
    visit_pages(store, number..=number, control, |_, data| {
        end = Some(i64::from(number) * PAGE_BYTES as i64 + data.len() as i64);
        Ok(())
    })?;
    end.ok_or_else(|| StorageBackendError::Other("large object end page is missing".into()))
}

fn position(offset: i64) -> Result<(u32, usize), LargeObjectError> {
    if !(0..=MAX_BYTES).contains(&offset) {
        return Err(LargeObjectError::Seek(offset));
    }
    Ok((
        (offset / PAGE_BYTES as i64) as u32,
        (offset % PAGE_BYTES as i64) as usize,
    ))
}

/// Copy as many bytes as the object contains at this offset. Bytes after the returned count remain in the caller’s buffer.
pub fn read(
    store: &dyn DocumentStore,
    offset: i64,
    output: &mut [u8],
    control: &StorageReadControl,
) -> Result<usize, LargeObjectError> {
    let (first, _) = position(offset)?;
    let available = (size(store, control)? - offset).max(0);
    let count = output
        .len()
        .min(usize::try_from(available).unwrap_or(usize::MAX));
    if count == 0 {
        return Ok(0);
    }
    let end = offset + count as i64;
    let (last, _) = position(end - 1)?;
    let output = &mut output[..count];
    output.fill(0);
    visit_pages(store, first..=last, control, |number, data| {
        let start = i64::from(number) * PAGE_BYTES as i64;
        let data_end = start + data.len() as i64;
        let from = start.max(offset);
        let to = data_end.min(end);
        if from < to {
            output[(from - offset) as usize..(to - offset) as usize]
                .copy_from_slice(&data[(from - start) as usize..(to - start) as usize]);
        }
        Ok(())
    })?;
    Ok(count)
}

/// Load one existing page into a zero-initialized buffer before changing a portion of it.
fn copy_page(
    store: &dyn DocumentStore,
    number: u32,
    buffer: &mut [u8; PAGE_BYTES],
    control: &StorageReadControl,
) -> StorageBackendResult<usize> {
    let mut length = 0;
    visit_pages(store, number..=number, control, |_, data| {
        buffer[..data.len()].copy_from_slice(data);
        length = data.len();
        Ok(())
    })?;
    Ok(length)
}

/// Overwrite the supplied byte range, allocating only the pages that receive bytes.
pub fn write(
    store: &mut dyn DocumentStore,
    offset: i64,
    data: &[u8],
    control: &StorageReadControl,
) -> Result<(), LargeObjectError> {
    write_pages(&mut LivePages(store), offset, data, control)
}

fn write_pages(
    target: &mut impl PageTarget,
    offset: i64,
    data: &[u8],
    control: &StorageReadControl,
) -> Result<(), LargeObjectError> {
    let (mut number, mut within) = position(offset)?;
    if data.len() as u64 > (MAX_BYTES - offset) as u64 {
        return Err(LargeObjectError::Write(data.len()));
    }
    control.check()?;
    let mut remaining = data;
    while !remaining.is_empty() {
        let count = remaining.len().min(PAGE_BYTES - within);
        let (fragment, rest) = remaining.split_at(count);
        if count == PAGE_BYTES {
            target.put(number, fragment, control)?;
        } else {
            let mut buffer = [0; PAGE_BYTES];
            let previous = copy_page(target.source(), number, &mut buffer, control)?;
            let end = within + count;
            buffer[within..end].copy_from_slice(fragment);
            target.put(number, &buffer[..previous.max(end)], control)?;
        }
        remaining = rest;
        number += 1;
        within = 0;
    }
    Ok(())
}

/// `PostgreSQL` materializes the final page even when the requested length ends exactly at its start.
pub fn truncate(
    store: &mut dyn DocumentStore,
    length: i64,
    control: &StorageReadControl,
) -> Result<(), LargeObjectError> {
    truncate_pages(&mut LivePages(store), length, control)
}

fn truncate_pages(
    target: &mut impl PageTarget,
    length: i64,
    control: &StorageReadControl,
) -> Result<(), LargeObjectError> {
    let (number, bytes) = position(length).map_err(|_| LargeObjectError::Truncate(length))?;
    let mut buffer = [0; PAGE_BYTES];
    if bytes > 0 {
        copy_page(target.source(), number, &mut buffer, control)?;
    }
    target.put(number, &buffer[..bytes], control)?;
    target.remove_after(number, control)?;
    Ok(())
}

#[cfg(test)]
mod tests;
