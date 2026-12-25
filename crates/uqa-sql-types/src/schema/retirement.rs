//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Shared schemas transfer their original fields to the bounded retirement cursor.

pub(in crate::schema) mod fields;
mod index;
pub(in crate::schema) mod maps;

use super::{RowSchema, SchemaIndex};

use std::{
    ops::{Deref, DerefMut},
    sync::Arc,
};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct IndexOwner(Option<Arc<SchemaIndex>>);

impl IndexOwner {
    pub(super) fn new(index: SchemaIndex) -> Self {
        Self(Some(Arc::new(index)))
    }
}
impl Deref for IndexOwner {
    type Target = Arc<SchemaIndex>;
    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("live row schema")
    }
}
impl DerefMut for IndexOwner {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().expect("live row schema")
    }
}
impl std::fmt::Debug for IndexOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.deref().fmt(f)
    }
}
impl IndexOwner {
    fn take_retirement(&mut self) -> Retirement {
        Retirement {
            fields: self
                .0
                .take()
                .and_then(Arc::into_inner)
                .map(index::Fields::from),
        }
    }
}

pub struct Retirement {
    fields: Option<index::Fields>,
}
impl Retirement {
    pub fn advance(&mut self) -> bool {
        if self.fields.retire_step() {
            self.fields = None;
            true
        } else {
            false
        }
    }
}
impl Drop for Retirement {
    fn drop(&mut self) {
        while !self.advance() {}
    }
}
impl RowSchema {
    /// Consuming cleanup detaches the last owned generation; surviving readers keep its original fields and lease.
    pub fn take_retirement(&mut self) -> Retirement {
        self.index.take_retirement()
    }

    pub async fn retire_from<W: crate::catalog::work::Work>(
        mut self,
        control: &uqa_core::memory::ProductionControl<'_>,
        work: &mut W,
    ) -> Result<(), crate::SQLError> {
        let mut retirement = self.take_retirement();
        loop {
            control.check()?;
            work.checkpoint().await?;
            control.check()?;
            if retirement.advance() {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests;

// A schema owns column metadata, with no expression trees or query continuations.
// Retire vectors from the tail so the vector itself records the remaining work.
pub(super) trait Retire {
    fn retire_step(&mut self) -> bool;
    fn retire(&mut self) {
        while !self.retire_step() {}
    }
}

macro_rules! retire_fields {
    ($($field:expr),* $(,)?) => { true $(&& $field.retire_step())* };
}
pub(super) use retire_fields;

impl<T: Retire> Retire for Option<T> {
    fn retire_step(&mut self) -> bool {
        self.as_mut().is_none_or(Retire::retire_step)
    }
}

impl<T: Retire, U: Retire> Retire for (T, U) {
    fn retire_step(&mut self) -> bool {
        self.0.retire_step() && self.1.retire_step()
    }
}

impl<T: Retire> Retire for Vec<T> {
    fn retire_step(&mut self) -> bool {
        let Some(item) = self.last_mut() else {
            return true;
        };
        if item.retire_step() {
            self.pop();
        }
        false
    }
}

impl Retire for crate::ColumnType {
    fn retire_step(&mut self) -> bool {
        crate::ColumnType::retire_step(self)
    }
}

pub(super) struct Pending<T: Retire>(T);
impl<T: Retire> Pending<T> {
    pub(super) fn new(value: T) -> Self {
        Self(value)
    }
}
impl<T: Retire> Retire for Pending<T> {
    fn retire_step(&mut self) -> bool {
        self.0.retire_step()
    }
}
impl<T: Retire> Drop for Pending<T> {
    fn drop(&mut self) {
        self.retire();
    }
}
