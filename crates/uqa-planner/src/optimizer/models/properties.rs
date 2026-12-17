//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Check semantic claims independently of sampled cardinalities. In
//! particular, a distinct count from ANALYZE cannot establish a key.
use super::{invalid, ModelField, ModelPlanning, ProductionControl, ProductionVec, SQLError};
use uqa_core::memory::Produced;
use uqa_sql::catalog::extensions::models::ModelProperties;

pub(super) struct Key<'a> {
    positions: &'a [u32],
    pub column: Option<&'a str>,
}

impl<'a> Key<'a> {
    pub fn check(
        input: &ModelPlanning<'_>,
        columns: &'a [ModelField],
        aliases: &'a [String],
        properties: ModelProperties<'a>,
    ) -> Result<Self, SQLError> {
        let positions = properties.unique_key;
        if positions.len() > columns.len() {
            return Err(invalid("key exceeds output width"));
        }
        let mut column = None;
        for (i, &position) in positions.iter().enumerate() {
            input.control.check()?;
            let index = position as usize;
            let field = columns
                .get(index)
                .ok_or_else(|| invalid("unbound key column"))?;
            if field.nullable || positions[..i].contains(&position) {
                return Err(invalid("nullable or repeated key column"));
            }
            if positions.len() == 1 {
                column = Some(aliases.get(index).unwrap_or(&field.name).as_str());
            }
        }
        Ok(Self { positions, column })
    }
    pub fn retain(&self, control: &ProductionControl<'_>) -> Result<Produced<Vec<u32>>, SQLError> {
        let mut positions = ProductionVec::new(*control);
        positions.extend_from_slice(self.positions)?;
        Ok(positions.finish()?)
    }
}
