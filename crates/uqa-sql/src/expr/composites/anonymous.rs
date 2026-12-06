//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Connection-local type modifiers of anonymous SQL row descriptors.

use std::{fmt, sync::Mutex};
use uqa_core::{
    memory::{Budgeted, BudgetedVec, MemoryBudget, OwnedMap, ProductionControl},
    RecordFieldType,
};

use crate::SQLError;

/// The row type identity stored in a heap tuple. Named composites and unregistered record variables have the unspecified type modifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TupleType {
    pub oid: u32,
    pub modifier: i32,
}

impl TupleType {
    pub const fn unmodified(oid: u32) -> Self {
        Self { oid, modifier: -1 }
    }

    pub const fn anonymous() -> Self {
        Self::unmodified(crate::catalog::operators::OperandType::Record as u32)
    }

    /// An anonymous ROW returns the producer's field types, including a typed NULL's width and collation.
    pub fn from_row(
        row: &uqa_core::RowValue,
        catalog: Option<&dyn super::CompositeTypeCatalog>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        control.check()?;
        let mut identity = Self::anonymous();
        if let (Some(fields), Some(types)) = (
            row.field_types(),
            catalog.and_then(super::CompositeTypeCatalog::anonymous_record_types),
        ) {
            identity.modifier = types.assign_constructor(fields, control)?;
        }
        Ok(identity)
    }
}

/// The default name of a zero-based ROW constructor field.
pub struct AnonymousFieldName(pub usize);

impl AnonymousFieldName {
    const PREFIX: char = 'f';

    pub(crate) fn position(name: &str) -> Option<usize> {
        let position = name.strip_prefix(Self::PREFIX)?;
        if position.starts_with('0') || !position.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        position.parse::<usize>().ok()?.checked_sub(1)
    }
}

impl fmt::Display for AnonymousFieldName {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            output,
            "{}{}",
            Self::PREFIX,
            self.0.checked_add(1).ok_or(fmt::Error)?
        )
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Attribute<N> {
    name: Option<N>,
    type_oid: u32,
    type_modifier: i32,
    collation_oid: u32,
}

impl Attribute<Box<str>> {
    fn borrowed(&self) -> Attribute<&str> {
        Attribute {
            name: self.name.as_deref(),
            type_oid: self.type_oid,
            type_modifier: self.type_modifier,
            collation_oid: self.collation_oid,
        }
    }
}

/// A session assigns each distinct projected layout one modifier. Portal workers share the same owner and transaction rollback retains already assigned modifiers.
pub struct AnonymousRecordTypes {
    layouts: Mutex<OwnedMap<Vec<Attribute<Box<str>>>, i32>>,
    memory: MemoryBudget,
}

impl AnonymousRecordTypes {
    pub fn new(memory: &MemoryBudget) -> Self {
        Self {
            layouts: Mutex::default(),
            memory: memory.clone(),
        }
    }

    /// ROW constructors use the default positional field names.
    pub fn assign_constructor(
        &self,
        fields: &[RecordFieldType],
        control: &ProductionControl<'_>,
    ) -> Result<i32, SQLError> {
        self.assign(fields.iter().map(|ty| (None, *ty)), control)
    }

    /// Whole-row references retain the column names of the producer's bound namespace.
    pub fn assign_whole_row(
        &self,
        fields: &[crate::schema::WholeRowField<'_>],
        control: &ProductionControl<'_>,
    ) -> Result<i32, SQLError> {
        self.assign(
            fields.iter().map(|field| (Some(field.name), field.ty)),
            control,
        )
    }

    /// ROW constructors have positional names. A projected whole row supplies its column names, which can also be the positional defaults.
    pub fn assign<'a>(
        &self,
        fields: impl ExactSizeIterator<Item = (Option<&'a str>, RecordFieldType)> + Clone,
        control: &ProductionControl<'_>,
    ) -> Result<i32, SQLError> {
        control.check()?;
        let attributes = fields.enumerate().map(|(i, (name, ty))| Attribute {
            name: name.filter(|name| AnonymousFieldName::position(name) != Some(i)),
            type_oid: ty.oid,
            type_modifier: ty.type_modifier,
            collation_oid: ty.collation_oid.unwrap_or_default(),
        });
        let mut layouts = self
            .layouts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(modifier) = layouts.get_by(|stored| {
            attributes
                .clone()
                .zip(stored)
                .map(|(input, retained)| input.cmp(&retained.borrowed()))
                .find(|order| !order.is_eq())
                .unwrap_or_else(|| attributes.len().cmp(&stored.len()))
        }) {
            control.check()?;
            return Ok(*modifier);
        }
        let modifier = i32::try_from(layouts.len()).map_err(|_| SQLError::Routine {
            sqlstate: "54000".into(),
            message: "too many anonymous record types".into(),
        })?;
        let mut owned = BudgetedVec::new(&self.memory);
        owned.reserve(attributes.len())?;
        let mut names = self.memory.empty_reservation();
        for field in attributes {
            control.check()?;
            if let Some(name) = field.name {
                names.grow(name.len())?;
            }
            owned.push(Attribute {
                name: field.name.map(Box::from),
                type_oid: field.type_oid,
                type_modifier: field.type_modifier,
                collation_oid: field.collation_oid,
            })?;
        }
        let (fields, mut memory) = owned.into_parts();
        memory.absorb(names);
        control.check()?;
        layouts.insert_admitted_key(Budgeted::new(fields, memory), modifier)?;
        Ok(modifier)
    }
}

#[cfg(test)]
mod tests;
