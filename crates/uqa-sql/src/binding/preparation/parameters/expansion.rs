//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stable target and constructor identities keep field labels until scalar selection is complete.

use super::{
    AnalysisIdentity, AnalysisMap, AnalysisVec, ExpressionType, LiteralInput, ParameterTypes,
    Produced, ProductionControl, SQLError, ScalarExpr,
};

type Names = AnalysisVec<Produced<String>>;
type RowFields = AnalysisVec<(usize, Names)>;

#[derive(Default)]
pub(super) struct FieldExpansions {
    items: AnalysisMap<AnalysisIdentity<ScalarExpr>, Names>,
    rows: AnalysisMap<AnalysisIdentity<ScalarExpr>, RowFields>,
}

impl FieldExpansions {
    pub(super) fn new(control: &ProductionControl<'_>) -> Self {
        Self {
            items: AnalysisMap::new(control),
            rows: AnalysisMap::new(control),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty() && self.rows.is_empty()
    }
}

fn names(
    fields: &[(Produced<String>, ExpressionType)],
    control: &ProductionControl<'_>,
) -> Result<Names, SQLError> {
    let mut names = AnalysisVec::new(control);
    names.reserve(fields.len(), control)?;
    for (name, _) in fields {
        names.push(control.copy_text(name)?, control)?;
    }
    Ok(names)
}

impl<I: LiteralInput> ParameterTypes<'_, I> {
    pub(in crate::binding::preparation) fn retain_fields(
        &mut self,
        expression: &ScalarExpr,
        fields: &[(Produced<String>, ExpressionType)],
    ) -> Result<(), SQLError> {
        let names = names(fields, &self.control())?;
        self.field_expansions
            .items
            .insert(AnalysisIdentity::from(expression), names)?;
        Ok(())
    }

    pub(in crate::binding::preparation) fn retain_row_fields(
        &mut self,
        row: &ScalarExpr,
        position: usize,
        fields: &[(Produced<String>, ExpressionType)],
    ) -> Result<(), SQLError> {
        let control = self.control().capture();
        let control = control.control();
        let key = AnalysisIdentity::from(row);
        let mut selected = self
            .field_expansions
            .rows
            .remove(&key)
            .unwrap_or_else(|| AnalysisVec::new(&control));
        selected.truncate(selected.partition_point(|(i, _)| *i < position));
        selected.push((position, names(fields, &control)?), &control)?;
        self.field_expansions.rows.insert(key, selected)?;
        Ok(())
    }
}

use crate::{
    ast::{FunctionBinding, FunctionDispatch},
    catalog::work::{inline, Work},
    plan::{MetadataObserver, MetadataTarget, OwnedProjection, OwnedScalarExpr},
    type_resolution::field_selection,
};
use uqa_core::{memory::ProductionVec, Value};

/// Distribute an already analyzed input to each attribute, as in the parser's
/// field selection. In particular a volatile source is evaluated per field.
fn select(
    expression: &ScalarExpr,
    fields: Names,
    control: &ProductionControl<'_>,
    mut emit: impl FnMut(OwnedScalarExpr, Produced<String>) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    let base = field_selection::expansion_base(expression)
        .ok_or_else(|| SQLError::Internal("row expansion lost its field selector".into()))?;
    for name in fields {
        control.check()?;
        let binding =
            FunctionBinding::dispatched_with_control(FunctionDispatch::FieldSelect, control)?;
        let (text, memory) = control.copy_text(&name)?.into_parts();
        let field = OwnedScalarExpr::literal(control.finish(Value::Str(text), memory)?, control)?;
        let value = OwnedScalarExpr::call(
            control.copy_text(&binding.name)?,
            Some(binding),
            [base.copy_for_rewrite(control)?, field].into_iter(),
            control,
        )?;
        emit(value, name)?;
    }
    Ok(())
}

impl FieldExpansions {
    pub(super) fn install(
        &mut self,
        plan: &mut impl MetadataTarget,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        inline(self.install_from(plan, control, &mut ()))
    }

    pub(super) async fn install_from<W: Work + Send>(
        &mut self,
        plan: &mut impl MetadataTarget,
        control: &ProductionControl<'_>,
        work: &mut W,
    ) -> Result<(), SQLError> {
        if !self.items.is_empty() {
            plan.apply_metadata_from(self, control, work).await?;
        }
        Ok(())
    }

    pub(super) fn constructor(
        &mut self,
        key: AnalysisIdentity<ScalarExpr>,
        expression: &ScalarExpr,
        columns: &mut Option<super::RowExpansion>,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let Some(selected) = self.rows.remove(&key) else {
            return Ok(());
        };
        let ScalarExpr::Row(items) = expression else {
            return Err(SQLError::Internal("expected a row constructor".into()));
        };
        let columns = columns.get_or_insert_with(|| AnalysisVec::new(control));
        for (position, names) in selected {
            let mut values = ProductionVec::new(*control);
            select(&items[position], names, control, |field, _| {
                values.push_produced(control.finish(field, control.empty_reservation())?)?;
                Ok(())
            })?;
            columns.push((position, values.finish()?), control)?;
        }
        columns.sort_unstable_by_key(|(position, _)| *position);
        Ok(())
    }
}

impl<W: Work> MetadataObserver<W> for FieldExpansions {
    fn visit_table_queries(&self) -> bool {
        true
    }

    fn expands_fields(&self) -> bool {
        !self.items.is_empty()
    }

    fn expanded_fields(
        &mut self,
        expression: &ScalarExpr,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Vec<OwnedProjection>>>, SQLError> {
        let Some(names) = self.items.remove(&AnalysisIdentity::from(expression)) else {
            return Ok(None);
        };
        let mut fields = ProductionVec::new(*control);
        select(expression, names, control, |expression, name| {
            let projection = OwnedProjection {
                expression,
                alias: Some(name),
            };
            fields.push_produced(control.finish(projection, control.empty_reservation())?)?;
            Ok(())
        })?;
        Ok(Some(fields.finish()?))
    }
}
