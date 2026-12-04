//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::ast::{ColumnDef, ColumnType};

/// Per-field collations for SQL key equality. An omitted trailing field uses its ordinary equality. Fixed deterministic collations distinguish byte strings and do not need a slot.
#[derive(Clone, Debug, Default)]
pub struct KeyCollations(Vec<Option<u32>>);

impl KeyCollations {
    /// Add the next key attribute in declaration order. Only collations whose equality needs a provider occupy a slot.
    pub(crate) fn select(&mut self, position: usize, ty: Option<&ColumnType>, oid: Option<u32>) {
        let Some(oid) = oid.and_then(|oid| super::comparison_collation(ty, oid)) else {
            return;
        };
        if super::system_collation(i64::from(oid))
            .is_some_and(|entry| entry.definition.deterministic)
        {
            return;
        }
        self.0.resize(position, None);
        self.0.push(Some(oid));
    }

    pub fn from_columns(names: &[String], columns: &[ColumnDef]) -> Result<Self, crate::SQLError> {
        let mut selections = Self::default();
        for (position, name) in names.iter().enumerate() {
            let column = columns
                .iter()
                .find(|column| &column.name == name)
                .ok_or_else(|| crate::SQLError::UnknownColumn(name.clone()))?;
            selections.select(position, Some(&column.ty), column.collation_oid);
        }
        Ok(selections)
    }

    /// SQL equality for an already coerced field. A record selects its own field collations.
    pub fn equal_at(
        &self,
        position: usize,
        left: &uqa_core::Value,
        right: &uqa_core::Value,
        catalog: &dyn crate::expr::SQLValueCatalog,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, crate::SQLError> {
        crate::expr::equal_typed_values_with_catalog_and_collation(
            left,
            right,
            self.get(position)
                .unwrap_or(super::DEFAULT_COLLATION_OID as u32),
            control,
            Some(catalog),
        )
    }

    pub fn values_equal(
        &self,
        left: &[uqa_core::Value],
        right: &[uqa_core::Value],
        catalog: &dyn crate::expr::SQLValueCatalog,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, crate::SQLError> {
        for (position, (left, right)) in left.iter().zip(right).enumerate() {
            if !self.equal_at(position, left, right, catalog, control)? {
                return Ok(false);
            }
        }
        Ok(left.len() == right.len())
    }

    pub fn get(&self, position: usize) -> Option<u32> {
        self.0.get(position).copied().flatten()
    }

    pub fn selected(&self) -> impl Iterator<Item = (usize, u32)> + '_ {
        self.0
            .iter()
            .enumerate()
            .filter_map(|(position, oid)| oid.map(|oid| (position, oid)))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
