//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Copy a bounded, ascending storage page before returning to a callback.

use super::{
    effects::{check_record, BatchLimit},
    size, ModelControl, ModelError, ModelResult, Read, Section,
};
use uqa_core::memory::{BudgetedVec, MemoryBudget};

#[derive(Debug)]
pub struct Record {
    key: BudgetedVec<u8>,
    value: BudgetedVec<u8>,
}

impl Record {
    pub fn key(&self) -> &[u8] {
        &self.key
    }
    pub fn value(&self) -> &[u8] {
        &self.value
    }
}

#[derive(Debug)]
pub struct Page {
    records: BudgetedVec<Record>,
    more: bool,
}

impl Page {
    pub fn records(&self) -> &[Record] {
        &self.records
    }
    pub fn has_more(&self) -> bool {
        self.more
    }
}

pub struct PageWriter<'a> {
    pub(super) control: &'a ModelControl,
    pub(super) request: Read<'a>,
    pub(super) section: &'a Section,
    limit: BatchLimit,
    page: Page,
}

fn copy(input: &[u8], memory: &MemoryBudget) -> ModelResult<BudgetedVec<u8>> {
    let mut output = BudgetedVec::new(memory);
    output.extend_from_slice(input)?;
    Ok(output)
}

impl<'a> PageWriter<'a> {
    pub(super) fn new(
        control: &'a ModelControl,
        request: Read<'a>,
        section: &'a Section,
    ) -> ModelResult<Self> {
        Ok(Self {
            control,
            request,
            section,
            limit: BatchLimit::new(size(request.maximum_rows.get())?, control)?,
            page: Page {
                records: BudgetedVec::new(&control.memory),
                more: false,
            },
        })
    }

    /// The first record that does not fit establishes a continuation. Stop the
    /// provider traversal when this returns false. Resume strictly after the
    /// last accepted key, in the same snapshot.
    pub fn push(&mut self, key: &[u8], value: &[u8]) -> ModelResult<bool> {
        self.control.check()?;
        check_record(self.section, key, value)?;
        if self.page.more
            || !self.request.selection.contains(key)
            || self
                .page
                .records
                .last()
                .is_some_and(|last| last.key() >= key)
        {
            return Err(ModelError::Protocol("unordered or out-of-bounds page"));
        }
        let bytes = key
            .len()
            .checked_add(value.len())
            .ok_or(ModelError::Limit("record size"))?;
        if self.page.records.len() == size(self.request.maximum_rows.get())?
            || !self.limit.fits(bytes)
        {
            if self.page.records.is_empty() {
                return Err(ModelError::Limit("single record"));
            }
            self.page.more = true;
            return Ok(false);
        }
        self.limit.charge(bytes)?;
        self.page.records.push(Record {
            key: copy(key, &self.control.memory)?,
            value: copy(value, &self.control.memory)?,
        })?;
        Ok(true)
    }

    pub(super) fn finish(self) -> Page {
        self.page
    }
}
