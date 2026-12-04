//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A descriptor retains its read snapshot, byte offset and opening transaction boundary.

use parking_lot::Mutex;
use std::{collections::BTreeMap, sync::Arc};
use uqa_sql::SQLError;
use uqa_storage::DocumentStore;

pub type PageStore = Arc<dyn DocumentStore>;

pub enum PageView {
    Snapshot(Option<PageStore>),
    Current,
}

pub struct Descriptor {
    pub(super) oid: u32,
    pub(super) view: PageView,
    pub(super) offset: Mutex<i64>,
    opened: u64,
}

#[derive(Default)]
pub struct LargeObjectDescriptors {
    entries: BTreeMap<i32, Arc<Descriptor>>,
    last_open: u64,
}

fn missing(fd: i32) -> SQLError {
    super::error("42704", format!("invalid large-object descriptor: {fd}"))
}

impl LargeObjectDescriptors {
    pub fn mark(&self) -> u64 {
        self.last_open
    }

    /// Keep the original offsets and closures of descriptors that predate the rollback.
    pub fn rollback_to(&mut self, mark: u64) {
        self.entries
            .retain(|_, descriptor| descriptor.opened <= mark);
    }

    pub fn finish_transaction(&mut self) {
        self.entries.clear();
        self.last_open = 0;
    }

    pub fn unlink(&mut self, oid: u32) {
        self.entries.retain(|_, descriptor| descriptor.oid != oid);
    }

    pub(super) fn open(&mut self, oid: u32, view: PageView) -> Result<i32, SQLError> {
        let exhausted = || super::error("54000", "too many large object descriptors");
        let mut fd = 0_i32;
        while self.entries.contains_key(&fd) {
            fd = fd.checked_add(1).ok_or_else(exhausted)?;
        }
        self.last_open = self.last_open.checked_add(1).ok_or_else(exhausted)?;
        self.entries.insert(
            fd,
            Arc::new(Descriptor {
                oid,
                view,
                offset: Mutex::new(0),
                opened: self.last_open,
            }),
        );
        Ok(fd)
    }

    pub(super) fn get(&self, fd: i32) -> Result<Arc<Descriptor>, SQLError> {
        self.entries.get(&fd).cloned().ok_or_else(|| missing(fd))
    }

    pub(super) fn close(&mut self, fd: i32) -> Result<(), SQLError> {
        self.entries
            .remove(&fd)
            .map(|_| ())
            .ok_or_else(|| missing(fd))
    }
}
