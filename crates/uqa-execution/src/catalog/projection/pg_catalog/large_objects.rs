//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::catalog::{
    large_objects::PageSource,
    projection::helpers::{acl::bound_acl_array, rows::row},
    projection::{CatalogRequest, CatalogRows},
    CatalogReadView,
};
use std::{ops::Bound, sync::Arc};
use uqa_core::{memory::RetainedValue, DocId, Value};
use uqa_sql::{catalog::security::large_objects::LargeObjects, ResultRow, SQLError};
use uqa_storage::{
    document_store::read_document_ids,
    large_object::{page_number, visit_pages},
    read_control::StorageReadControl,
    DocumentStore, StorageBackendError, StorageBackendResult,
};

pub fn metadata(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    let definitions = &catalog.snapshot().definitions;
    definitions
        .large_objects
        .iter()
        .map(|(&oid, object)| {
            let acl = match &object.acl {
                Some(entries) => bound_acl_array(&definitions.roles, entries, "large object ACL")?,
                None => Value::Null,
            };
            Ok(row([
                ("oid", Value::Int(i64::from(oid))),
                ("lomowner", Value::Int(object.owner.oid)),
                ("lomacl", acl),
            ]))
        })
        .collect()
}

pub(crate) fn pages(
    catalog: &CatalogReadView,
    request: &CatalogRequest,
) -> Result<CatalogRows, SQLError> {
    let objects = &catalog.snapshot().definitions.large_objects;
    if objects.is_empty() {
        return Ok(CatalogRows::Materialized(Vec::new()));
    }
    let (source, control) = catalog.large_object_pages.as_ref().ok_or_else(|| {
        SQLError::Internal("large object pages have no retained storage snapshot".into())
    })?;
    let mut pages = PageRows {
        objects: objects.clone(),
        source: source.clone(),
        control: control.clone(),
        include_data: request.includes("data"),
        oid: None,
        store: None,
        after: None,
    };
    Ok(CatalogRows::Stream(Box::new(
        std::iter::from_fn(move || {
            pages
                .next_row()
                .map_err(|error| {
                    crate::storage_errors::storage_error("read pg_largeobject", &error)
                })
                .transpose()
        })
        .fuse(),
    )))
}

struct PageRows {
    objects: RetainedValue<LargeObjects>,
    source: PageSource,
    control: StorageReadControl,
    include_data: bool,
    oid: Option<u32>,
    store: Option<Arc<dyn DocumentStore>>,
    after: Option<DocId>,
}

impl PageRows {
    fn next_row(&mut self) -> StorageBackendResult<Option<ResultRow>> {
        loop {
            self.control.check()?;
            if let (Some(oid), Some(store)) = (self.oid, &self.store) {
                let ids = read_document_ids(store.as_ref(), self.after, 1, &self.control)?;
                if let Some(&id) = ids.first() {
                    let number = page_number(id)?;
                    let data = if self.include_data {
                        let mut bytes = None;
                        visit_pages(store.as_ref(), number..=number, &self.control, |_, data| {
                            bytes = Some(Value::Bytes(data.to_vec()));
                            Ok(())
                        })?;
                        bytes.ok_or_else(|| {
                            StorageBackendError::Other(format!(
                                "large object {oid} is missing retained page {number}"
                            ))
                        })?
                    } else {
                        Value::Null
                    };
                    self.after = Some(id);
                    return Ok(Some(row([
                        ("loid", Value::Int(i64::from(oid))),
                        ("pageno", Value::Int(i64::from(number))),
                        ("data", data),
                    ])));
                }
            }
            let bound = self.oid.as_ref().map_or(Bound::Unbounded, Bound::Excluded);
            let Some(&oid) = self.objects.first_durable_key_from(bound) else {
                return Ok(None);
            };
            self.oid = Some(oid);
            self.store = self.source.store(oid);
            self.after = None;
        }
    }
}
