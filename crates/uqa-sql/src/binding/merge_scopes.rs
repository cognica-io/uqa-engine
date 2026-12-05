//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation visibility in MERGE actions whose candidate row has only one side.

use super::{overlay_outer_schema_with_control, RowSchema};
use crate::{plan::MergePlan, SQLError};
use uqa_core::memory::ProductionControl;

impl MergePlan {
    pub(crate) fn has_target_only_action(&self) -> bool {
        self.when_clauses
            .iter()
            .any(|clause| clause.input_scope(false, true, false))
    }

    pub(crate) fn has_source_only_action(&self) -> bool {
        self.when_clauses
            .iter()
            .any(|clause| clause.input_scope(false, false, true))
    }

    /// Keep the absent relation visible for diagnostics while resolving values from the available side and enclosing query.
    pub(super) fn unmatched_scopes(
        &self,
        target: &RowSchema,
        source: &RowSchema,
        outer: Option<&RowSchema>,
        control: &ProductionControl<'_>,
    ) -> Result<(RowSchema, RowSchema), SQLError> {
        let target_only = self.has_target_only_action();
        let source_only = self.has_source_only_action();
        if !target_only && !source_only {
            return Ok((target.clone(), source.clone()));
        }
        let qualifier = self
            .target_alias
            .as_deref()
            .unwrap_or(&self.target_qualifier);
        let target = RowSchema::with_relation_qualifier_with_control(target, qualifier, control)?;
        let scope = |input: &RowSchema, unavailable: &RowSchema, selected: bool| {
            if !selected {
                return Ok(input.clone());
            }
            let visible =
                RowSchema::with_unavailable_names_with_control(input, unavailable, false, control)?;
            overlay_outer_schema_with_control(&visible, outer, control)
        };
        Ok((
            scope(&target, source, target_only)?,
            scope(source, &target, source_only)?,
        ))
    }
}
