//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::remapping;
use crate::{RowSchema, SQLError};
use uqa_core::memory::ProductionControl;
impl RowSchema {
    /// An explicit join publishes its ordinary columns and keeps each scanned tuple system attribute at its original qualified physical slot.
    pub fn qualified_join_system_columns_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>, SQLError> {
        control.check()?;
        let system_column = |position: usize| {
            let identity = &self.identities()[position];
            identity.qualifier().is_some()
                && !self.wildcard_position_visible(position)
                && crate::schema::columns::SystemAttribute::row_attribute(identity.column())
                    .is_some()
        };
        if !self.wildcard_hidden_positions().any(system_column) {
            return Ok(None);
        }
        let column = |position: usize| {
            (
                &self.identities()[position],
                self.index.slots[position],
                self.column_type(position),
                self.inherited_column_collation(position),
            )
        };
        remapping::physical(
            self,
            self.columns()
                .iter()
                .enumerate()
                .filter(|(position, _)| !system_column(*position))
                .map(|(position, name)| {
                    let (identity, slot, ty, collation) = column(position);
                    (name.as_str(), identity, slot, ty, collation)
                }),
            self.wildcard_hidden_positions()
                .filter(|position| system_column(*position))
                .map(column),
            self.physical_width(),
            control,
        )
        .map(Some)
    }
}
