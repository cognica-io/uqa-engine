//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Visibility of a mutation target in INSERT inputs and unmatched MERGE actions.

use super::{overlay_outer_schema_with_control, RowSchema};
use crate::{
    plan::{InsertPlan, MergePlan, SourcePlan},
    SQLError,
};
use uqa_core::memory::ProductionControl;

impl InsertPlan {
    pub(super) fn value_scope(
        &self,
        target: &RowSchema,
        outer: Option<&RowSchema>,
        control: &ProductionControl<'_>,
    ) -> Result<RowSchema, SQLError> {
        RowSchema::with_unavailable_relation(
            outer.unwrap_or(&RowSchema::default()),
            target,
            &self.target_qualifier,
            self.target_alias.as_ref().map(|_| self.table.as_str()),
            control,
        )
    }
}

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
        let target_input = if target_only {
            let visible = match self.source.as_ref() {
                SourcePlan::Table {
                    name,
                    alias: Some(alias),
                    ..
                } => RowSchema::with_unavailable_relation(
                    &target,
                    source,
                    alias,
                    Some(name),
                    control,
                )?,
                _ => {
                    RowSchema::with_unavailable_names_with_control(&target, source, false, control)?
                }
            };
            overlay_outer_schema_with_control(&visible, outer, control)?
        } else {
            target.clone()
        };
        let source_input = if source_only {
            let visible = RowSchema::with_unavailable_relation(
                source,
                &target,
                qualifier,
                self.target_alias.as_ref().map(|_| self.target.as_str()),
                control,
            )?;
            overlay_outer_schema_with_control(&visible, outer, control)?
        } else {
            source.clone()
        };
        Ok((target_input, source_input))
    }
}
