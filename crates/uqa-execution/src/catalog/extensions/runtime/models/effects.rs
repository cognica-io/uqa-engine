//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrowed inputs and checked, data-only outputs for a single resume.
use super::{
    size, Action, Definition, ModelControl, ModelError, ModelResult, Page, Section, SectionID,
    SectionKind, Value,
};
use std::{
    num::NonZeroU32,
    ops::{Bound, RangeBounds},
};
use uqa_core::memory::BudgetedVec;
use uqa_storage::model_records::{ModelChange, ModelEdit};

pub enum HostResponse<'a> {
    Begin,
    Page(&'a Page),
    Staged,
    Consumed,
}

#[derive(Clone, Copy, Debug)]
pub enum Selection<'a> {
    Key(&'a [u8]),
    Range {
        start: Bound<&'a [u8]>,
        end: Bound<&'a [u8]>,
    },
}

impl<'a> Selection<'a> {
    pub(super) fn bounds(self) -> (Bound<&'a [u8]>, Bound<&'a [u8]>) {
        match self {
            Self::Key(key) => (Bound::Included(key), Bound::Included(key)),
            Self::Range { start, end } => (start, end),
        }
    }
    pub fn contains(self, key: &[u8]) -> bool {
        RangeBounds::<[u8]>::contains(&self.bounds(), key)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Read<'a> {
    pub section: SectionID,
    pub selection: Selection<'a>,
    pub maximum_rows: NonZeroU32,
}

#[derive(Clone, Copy, Debug)]
pub enum Change<'a> {
    /// Compare with the value seen in the private overlay, including absence.
    /// Storage also checks the entity version when publishing the command.
    Replace {
        section: SectionID,
        key: &'a [u8],
        expected: Option<&'a [u8]>,
        replacement: Option<&'a [u8]>,
    },
    /// Shared counts use the storage counter recipe. They cannot be overwritten.
    Counter {
        section: SectionID,
        key: &'a [u8],
        delta: i64,
    },
}

pub enum Effect<'a> {
    Read(Read<'a>),
    /// The descriptors belong to this effect. Keys and values can borrow
    /// the invocation directly without a self-referential descriptor array.
    Stage(BudgetedVec<Change<'a>>),
    /// Contiguous row-major cells. The selected schema supplies the width.
    Rows(&'a [Value]),
    Documents(&'a [uqa_core::DocId]),
    Complete(Option<&'a Value>),
}

impl<'a> Effect<'a> {
    pub fn stage(changes: &[Change<'a>], control: &ModelControl) -> ModelResult<Self> {
        let mut batch = BudgetedVec::new(control.memory());
        batch.extend_from_slice(changes)?;
        Ok(Self::Stage(batch))
    }
}

pub(super) struct BatchLimit {
    remaining: usize,
}

impl BatchLimit {
    pub(super) fn new(rows: usize, control: &ModelControl) -> ModelResult<Self> {
        if rows == 0 {
            return Err(ModelError::Protocol("empty batch"));
        }
        if rows > size(control.limits.batch_rows.get())? {
            return Err(ModelError::Limit("batch rows"));
        }
        Ok(Self {
            remaining: size(control.limits.batch_bytes.get())?,
        })
    }
    pub(super) fn fits(&self, bytes: usize) -> bool {
        bytes <= self.remaining
    }
    pub(super) fn charge(&mut self, bytes: usize) -> ModelResult<()> {
        self.remaining = self
            .remaining
            .checked_sub(bytes)
            .ok_or(ModelError::Limit("batch bytes"))?;
        Ok(())
    }
}

fn key_size(section: &Section, key: &[u8]) -> ModelResult<()> {
    if key.len() > size(section.key_bytes.get())? {
        return Err(ModelError::Limit("key bytes"));
    }
    Ok(())
}

impl Read<'_> {
    pub(super) fn validate<'a>(
        self,
        definition: Definition<'a>,
        action: Action<'_>,
        control: &ModelControl,
    ) -> ModelResult<&'a Section> {
        if self.maximum_rows > control.limits.batch_rows {
            return Err(ModelError::Limit("read rows"));
        }
        let section = definition
            .format
            .section(self.section)
            .ok_or(ModelError::Protocol("undeclared read section"))?;
        if let Action::Scan { path, .. } = action {
            let entity_lookup = section.kind == SectionKind::Entities
                && matches!(self.selection, Selection::Key(_));
            if self.section != path.section && !entity_lookup {
                return Err(ModelError::Protocol("unselected access path"));
            }
        }
        let (start, end) = self.selection.bounds();
        for key in [start, end] {
            if let Bound::Included(bytes) | Bound::Excluded(bytes) = key {
                key_size(section, bytes)?;
            }
        }
        Ok(section)
    }
}

pub(super) fn check_record(section: &Section, key: &[u8], value: &[u8]) -> ModelResult<()> {
    key_size(section, key)?;
    if value.len() > size(section.value_bytes.get())? {
        return Err(ModelError::Limit("value bytes"));
    }
    Ok(())
}

pub(super) type CheckedChange<'b, 'a> = (&'b Section, ModelChange<'a>);
impl<'a> Change<'a> {
    pub(super) fn check<'b>(
        self,
        definition: Definition<'b>,
        bytes: &mut BatchLimit,
    ) -> ModelResult<CheckedChange<'b, 'a>> {
        let (id, key) = match self {
            Self::Replace { section, key, .. } | Self::Counter { section, key, .. } => {
                (section, key)
            }
        };
        let section = definition
            .format
            .section(id)
            .ok_or(ModelError::Protocol("undeclared write section"))?;
        key_size(section, key)?;
        bytes.charge(key.len())?;
        match self {
            Self::Replace {
                expected,
                replacement,
                ..
            } => {
                if section.kind == SectionKind::Counter
                    || expected.is_none() && replacement.is_none()
                {
                    return Err(ModelError::Protocol("invalid replacement"));
                }
                for value in expected.into_iter().chain(replacement) {
                    check_record(section, key, value)?;
                    bytes.charge(value.len())?;
                }
                Ok((
                    section,
                    ModelChange {
                        section: id.0,
                        key,
                        edit: ModelEdit::Replace {
                            expected,
                            replacement,
                        },
                    },
                ))
            }
            Self::Counter { delta, .. } => {
                if section.kind != SectionKind::Counter {
                    return Err(ModelError::Protocol("counter in non-counter section"));
                }
                bytes.charge(size_of::<i64>())?;
                Ok((
                    section,
                    ModelChange {
                        section: id.0,
                        key,
                        edit: ModelEdit::Add(delta),
                    },
                ))
            }
        }
    }
}
