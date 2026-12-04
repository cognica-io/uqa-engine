//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrowed value traversal keeps its explicit stack in the selected allowance.

use super::{output::resource_error, BudgetedVec, ExecResult, Value};
use uqa_core::memory::MemoryBudget;

#[derive(Clone, Copy, Default)]
pub(super) struct KeyField {
    pub type_oid: Option<u32>,
    pub collation: Option<u32>,
}

pub(super) struct KeyChild<'a> {
    pub name: Option<&'a str>,
    pub value: &'a Value,
    pub field: KeyField,
}

pub(super) enum Children<'a> {
    Values(std::slice::Iter<'a, Value>, KeyField),
    Record(uqa_core::RecordIter<'a>),
    SQLRecord(uqa_sql::expr::SQLRecordFields<'a>, usize),
    Map(std::collections::btree_map::Iter<'a, String, Value>),
}

impl<'a> Children<'a> {
    pub(super) fn array(array: &'a uqa_core::ArrayValue, collation: Option<u32>) -> Self {
        Self::Values(
            array.elements().iter(),
            KeyField {
                type_oid: array.element_type_oid(),
                collation,
            },
        )
    }

    pub(super) fn next(
        &mut self,
        catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<KeyChild<'a>>, uqa_sql::SQLError> {
        Ok(match self {
            Self::Values(values, field) => values.next().map(|value| KeyChild {
                name: None,
                value,
                field: *field,
            }),
            Self::Record(fields) => fields.next().map(|(_, value)| KeyChild {
                name: None,
                value,
                field: KeyField::default(),
            }),
            Self::SQLRecord(fields, index) => {
                let Some(value) = fields.value(*index) else {
                    return Ok(None);
                };
                let type_oid = fields.field_type_oid(*index);
                let collation = if matches!(value, Value::Null) {
                    None
                } else {
                    fields.comparison_collation(*index, type_oid, catalog, control)?
                };
                *index += 1;
                Some(KeyChild {
                    name: None,
                    value,
                    field: KeyField {
                        type_oid,
                        collation,
                    },
                })
            }
            Self::Map(fields) => fields.next().map(|(name, value)| KeyChild {
                name: Some(name),
                value,
                field: KeyField::default(),
            }),
        })
    }
}

pub(super) enum Frames<'a> {
    Owned(Vec<Children<'a>>),
    Budgeted(BudgetedVec<Children<'a>>),
}

impl<'a> Frames<'a> {
    pub(super) fn new(budget: Option<&MemoryBudget>) -> Self {
        match budget {
            Some(budget) => Self::Budgeted(BudgetedVec::new(budget)),
            None => Self::Owned(Vec::new()),
        }
    }

    pub(super) fn push(&mut self, value: Children<'a>) -> ExecResult<()> {
        match self {
            Self::Owned(values) => values.push(value),
            Self::Budgeted(values) => values.push(value).map_err(resource_error)?,
        }
        Ok(())
    }

    pub(super) fn last_mut(&mut self) -> Option<&mut Children<'a>> {
        match self {
            Self::Owned(values) => values.last_mut(),
            Self::Budgeted(values) => values.last_mut(),
        }
    }

    pub(super) fn pop(&mut self) {
        match self {
            Self::Owned(values) => {
                values.pop();
            }
            Self::Budgeted(values) => {
                values.pop();
            }
        }
    }
}
