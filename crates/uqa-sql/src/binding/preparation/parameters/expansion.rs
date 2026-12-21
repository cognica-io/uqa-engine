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

pub(in crate::binding::preparation) type Names = AnalysisVec<(Produced<String>, Option<Selection>)>;
use super::super::fields::expansion::Selection;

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

pub(in crate::binding::preparation) fn names(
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
    catalog::work::{inline, Work},
    plan::{MetadataObserver, MetadataTarget, OwnedProjection, OwnedScalarExpr},
    type_resolution::field_selection,
};
use uqa_core::memory::ProductionVec;

/// Distribute an already analyzed input to each attribute, as in the parser's
/// field selection. In particular a volatile source is evaluated per field.
pub(in crate::binding::preparation) fn select(
    expression: &ScalarExpr,
    fields: Names,
    control: &ProductionControl<'_>,
    mut emit: impl FnMut(OwnedScalarExpr, Produced<String>) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    let base = field_selection::expansion_base(expression)
        .ok_or_else(|| SQLError::Internal("row expansion lost its field selector".into()))?;
    for (name, direct) in fields {
        control.check()?;
        let binding = match direct {
            Some(Selection::Column(column)) => {
                emit(column, name)?;
                continue;
            }
            Some(Selection::Record(binding)) => Some(binding),
            None => None,
        };
        let value = base
            .copy_for_rewrite(control)?
            .select_bound_field(&name, binding, control)?;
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

/// Preserve the analyzer's choice of a qualified name or a logical position
/// when one ROW wildcard contributes several scalar sites.
fn stored_column(column: &ScalarExpr) -> Result<crate::ast::Expr, SQLError> {
    use crate::ast::Expr;
    match column {
        ScalarExpr::Column(name) => Ok(Expr::Column(name.clone())),
        ScalarExpr::QualifiedColumn { qualifier, column } => Ok(Expr::QualifiedColumn {
            qualifier: qualifier.clone(),
            column: column.clone(),
        }),
        ScalarExpr::Position(slot) => Ok(Expr::Position(*slot)),
        _ => Err(SQLError::Internal(
            "expanded range lost its bound column".into(),
        )),
    }
}

impl super::InputConstants {
    /// Map only the original syntax occurrences. Repeated analysis of one
    /// expression cannot turn it into multiple stored stars.
    pub(in crate::binding::preparation) fn stored_fields(
        &self,
        plan: crate::plan::PlanRef<'_>,
    ) -> Result<Vec<crate::catalog::stored_ast::StoredFields>, SQLError> {
        if self.14.is_empty() && self.9.is_empty() {
            return Ok(Vec::new());
        }
        let mut ordered = Vec::new();
        let mut children = std::collections::BTreeMap::new();
        use crate::catalog::stored_ast::StoredFields;
        let labels = |names: &Names| {
            if names
                .iter()
                .any(|(_, direct)| matches!(direct, Some(Selection::Column(_))))
            {
                StoredFields::Range
            } else {
                StoredFields::Attributes(
                    names
                        .iter()
                        .map(|(name, selection)| {
                            let field = match selection {
                                Some(Selection::Record(binding)) => {
                                    binding.composite_field().cloned()
                                }
                                _ => None,
                            };
                            (name.to_string(), field)
                        })
                        .collect(),
                )
            }
        };
        crate::binding::syntax_sites::visit_definition(plan, &mut |expression| {
            let key = AnalysisIdentity::from(expression);
            if let ScalarExpr::Row(items) = expression {
                if let Some(columns) = self.9.get(&key) {
                    for (position, selection) in columns {
                        let selected = match selection {
                            super::RowSelection::Columns(columns) => StoredFields::Columns(
                                columns
                                    .iter()
                                    .map(|field| stored_column(field))
                                    .collect::<Result<_, _>>()?,
                            ),
                            super::RowSelection::Fields(names)
                                if names.iter().any(|(_, direct)| {
                                    matches!(direct, Some(Selection::Column(_)))
                                }) =>
                            {
                                StoredFields::Columns(
                                    names
                                        .iter()
                                        .map(|(_, direct)| {
                                            let Some(Selection::Column(column)) = direct else {
                                                return Err(SQLError::Internal(
                                                    "range contains a non-column field".into(),
                                                ));
                                            };
                                            stored_column(column)
                                        })
                                        .collect::<Result<_, SQLError>>()?,
                                )
                            }
                            super::RowSelection::Fields(names) => labels(names),
                        };
                        children.insert(AnalysisIdentity::from(&items[*position]), selected);
                    }
                }
            }
            if let Some(fields) = children.remove(&key) {
                ordered.push(fields);
            } else if field_selection::expansion_base(expression).is_some() {
                let fields =
                    self.14.items.get(&key).map(labels).ok_or_else(|| {
                        SQLError::Internal("missing stored field expansion".into())
                    })?;
                ordered.push(fields);
            }
            Ok(())
        })?;
        Ok(ordered)
    }
}
