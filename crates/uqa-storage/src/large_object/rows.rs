//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::page_end;
use crate::{
    document_store::{read_document_ids, read_stored_documents, Document},
    read_control::StorageReadControl,
    DocumentStore, StorageBackendError, StorageBackendResult,
};
use std::ops::RangeInclusive;
use uqa_core::{DocId, Value};

const ID_BATCH: usize = 32;
const DATA: &str = "data";

pub(super) fn page_id(number: u32) -> DocId {
    u64::from(number) + 1
}

pub fn page_number(id: DocId) -> StorageBackendResult<u32> {
    id.checked_sub(1)
        .and_then(|n| i32::try_from(n).ok())
        .map(i32::cast_unsigned)
        .ok_or_else(|| {
            StorageBackendError::Other(format!("invalid large object page identity {id}"))
        })
}

/// Visit the actual stored rows on the supplied snapshot, including empty terminal pages.
pub fn visit_pages(
    store: &dyn DocumentStore,
    range: RangeInclusive<u32>,
    control: &StorageReadControl,
    mut visit: impl FnMut(u32, &[u8]) -> StorageBackendResult<()>,
) -> StorageBackendResult<()> {
    control.check()?;
    let first = page_id(*range.start());
    let last = page_id(*range.end());
    if first == last {
        return visit_rows(store, &[first], control, &mut visit);
    }
    let mut after = first - 1;
    while after < last {
        let ids = read_document_ids(store, Some(after), ID_BATCH, control)?;
        let count = ids.partition_point(|&id| id <= last);
        if count == 0 {
            break;
        }
        visit_rows(store, &ids[..count], control, &mut visit)?;
        after = ids[count - 1];
        if count < ids.len() {
            break;
        }
    }
    Ok(())
}

fn visit_rows(
    store: &dyn DocumentStore,
    ids: &[DocId],
    control: &StorageReadControl,
    visit: &mut impl FnMut(u32, &[u8]) -> StorageBackendResult<()>,
) -> StorageBackendResult<()> {
    let page = read_stored_documents(store, ids, control)?;
    for (&id, row) in ids.iter().zip(page.iter()) {
        control.check()?;
        let Some(row) = row else { continue };
        let number = page_number(id)?;
        let data = page_data(number, row.fields())?;
        visit(number, data)?;
    }
    Ok(())
}

pub(super) fn page_data(number: u32, row: &Document) -> StorageBackendResult<&[u8]> {
    let Some(Value::Bytes(data)) = row.get(DATA) else {
        return Err(StorageBackendError::Other(format!(
            "large object page {number} has no binary data"
        )));
    };
    page_end(number, data.len())?;
    Ok(data)
}

pub(super) fn put_page(
    store: &mut dyn DocumentStore,
    number: u32,
    data: &[u8],
    control: &StorageReadControl,
) -> StorageBackendResult<()> {
    let (row, _memory) = page_document(data, control)?.into_parts();
    store.put(page_id(number), row)
}

pub(super) fn page_document(
    data: &[u8],
    control: &StorageReadControl,
) -> StorageBackendResult<uqa_core::memory::Budgeted<Document>> {
    control.check()?;
    let memory = control
        .memory()
        .reserve(data.len() + DATA.len() + size_of::<(String, Value)>())?;
    let row = Document::from([(DATA.to_owned(), Value::Bytes(data.to_vec()))]);
    Ok(uqa_core::memory::Budgeted::new(row, memory))
}

pub(super) fn remove_pages_after(
    store: &mut dyn DocumentStore,
    number: u32,
    control: &StorageReadControl,
) -> StorageBackendResult<()> {
    let mut after = page_id(number);
    loop {
        let ids = read_document_ids(store, Some(after), ID_BATCH, control)?;
        let Some(&last) = ids.last() else {
            return Ok(());
        };
        for &id in ids.iter() {
            control.check()?;
            store.delete(id)?;
        }
        after = last;
    }
}
