//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stable target and constructor identities keep field labels until scalar selection is complete.

use super::{
    AnalysisIdentity, AnalysisMap, AnalysisVec, LiteralInput, ParameterTypes, Produced,
    ProductionControl, SQLError, ScalarExpr,
};

pub(in crate::binding::preparation) type Names =
    AnalysisVec<(Produced<String>, Option<OwnedScalarExpr>)>;

#[derive(Default)]
pub(super) struct FieldExpansions {
    items: AnalysisMap<AnalysisIdentity<ScalarExpr>, Names>,
}

impl FieldExpansions {
    pub(super) fn new(control: &ProductionControl<'_>) -> Self {
        Self {
            items: AnalysisMap::new(control),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

fn names(
    fields: &mut [super::super::fields::expansion::Field],
    control: &ProductionControl<'_>,
) -> Result<Names, SQLError> {
    let mut names = AnalysisVec::new(control);
    names.reserve(fields.len(), control)?;
    for (name, _, direct) in fields {
        names.push((control.copy_text(name)?, direct.take()), control)?;
    }
    Ok(names)
}

impl super::RowSelection {
    pub(in crate::binding::preparation) fn fields(
        fields: &mut [super::super::fields::expansion::Field],
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        Ok(Self::Fields(names(fields, control)?))
    }
}

impl<I: LiteralInput> ParameterTypes<'_, I> {
    pub(in crate::binding::preparation) fn retain_fields(
        &mut self,
        expression: &ScalarExpr,
        fields: &mut [super::super::fields::expansion::Field],
    ) -> Result<(), SQLError> {
        let names = names(fields, &self.control())?;
        self.field_expansions
            .items
            .insert(AnalysisIdentity::from(expression), names)?;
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
pub(super) fn select(
    expression: &ScalarExpr,
    fields: Names,
    control: &ProductionControl<'_>,
    mut emit: impl FnMut(OwnedScalarExpr, Produced<String>) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    let base = field_selection::expansion_base(expression)
        .ok_or_else(|| SQLError::Internal("row expansion lost its field selector".into()))?;
    for (name, direct) in fields {
        control.check()?;
        if let Some(column) = direct {
            emit(column, name)?;
            continue;
        }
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

impl super::InputConstants {
    /// Map only the original syntax occurrences. Repeated analysis of one
    /// expression cannot turn it into multiple stored stars.
    pub(in crate::binding::preparation) fn stored_fields(
        &self,
        plan: crate::plan::PlanRef<'_>,
    ) -> Result<Vec<Vec<String>>, SQLError> {
        if self.14.is_empty() && self.9.is_empty() {
            return Ok(Vec::new());
        }
        let mut ordered = Vec::new();
        let mut children = std::collections::BTreeMap::new();
        let labels = |names: &Names| {
            names
                .iter()
                .map(|(name, _)| name.to_string())
                .collect::<Vec<String>>()
        };
        crate::binding::syntax_sites::visit_definition(plan, &mut |expression| {
            let key = AnalysisIdentity::from(expression);
            if let ScalarExpr::Row(items) = expression {
                if let Some(columns) = self.9.get(&key) {
                    for (position, selection) in columns {
                        if let super::RowSelection::Fields(names) = selection {
                            children
                                .insert(AnalysisIdentity::from(&items[*position]), labels(names));
                        }
                    }
                }
            }
            if field_selection::expansion_base(expression).is_some() {
                let fields = self
                    .14
                    .items
                    .get(&key)
                    .map(labels)
                    .or_else(|| children.remove(&key))
                    .ok_or_else(|| SQLError::Internal("missing stored field expansion".into()))?;
                ordered.push(fields);
            }
            Ok(())
        })?;
        Ok(ordered)
    }
}
