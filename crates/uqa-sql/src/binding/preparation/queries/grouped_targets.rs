//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Expand grouped targets before assigning output ordinals and grouping identities.

use super::super::parameters::{expansion, ParameterTypes};
use super::{
    overlay_outer_schema_with_control, AnalysisVec, LiteralInput, Preparation, QueryBlockPlan,
    RelationalPlan, RowSchema, SQLError, ScalarExpr, SchemaContext, Work,
};
use crate::plan::{MutableQueryPlan, OwnedProjection};
use crate::semantics::grouping_sets::group_slots;
use crate::type_resolution::field_selection;

pub(super) fn expands(block: &QueryBlockPlan) -> bool {
    (!block.group_by.is_empty() || !block.grouping_sets.is_empty())
        && block.projections.iter().any(|p| {
            matches!(p.expr, ScalarExpr::Star | ScalarExpr::QualifiedStar(_))
                || field_selection::expansion_base(&p.expr).is_some()
        })
}

impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    /// Use the discovered namespace to determine the target list. The normal pass
    /// binds constants, calls and subqueries only on the resulting stable nodes.
    pub(super) async fn grouped_targets<W: Work + Send>(
        &mut self,
        query: MutableQueryPlan,
        source: &RowSchema,
        outer: Option<&RowSchema>,
        work: &mut W,
    ) -> Result<MutableQueryPlan, SQLError> {
        let RelationalPlan::QueryBlock(block) = &query.root else {
            unreachable!("query block")
        };
        if !expands(block) {
            return Ok(query);
        }
        let owner = self.scope.control().capture();
        let control = owner.control();
        let input = overlay_outer_schema_with_control(source, outer, &control)?;
        let params = self.parameters.values()?;
        let mut analysis = Preparation {
            routines: self.routines,
            scope: self.scope,
            parameters: ParameterTypes::fixed_with_control(&params, &control)?,
            schema_expression: (),
            bound_condition_queries: self.bound_condition_queries,
        };
        let (query, written) = query.take_projections(&control)?;
        let RelationalPlan::QueryBlock(block) = &query.root else {
            unreachable!("query block")
        };
        let mut targets = AnalysisVec::new(&control);
        for target in written {
            let item = &*target.expression;
            // Descriptor discovery can enter a child query. Keep its resumable state
            // in an independent, admitted constructor just like source discovery.
            let fields = if W::MAY_SUSPEND {
                analysis
                    .grouped_fields(item, &input, &block.subqueries, work)?
                    .await?
            } else {
                crate::catalog::work::inline(analysis.expand_fields(
                    item,
                    &input,
                    &block.subqueries,
                    work,
                ))?
            };
            if let Some(mut fields) = fields {
                expansion::select(
                    item,
                    expansion::names(&mut fields, &control)?,
                    &control,
                    |expression, name| {
                        targets.push(
                            OwnedProjection {
                                expression,
                                alias: Some(name),
                            },
                            &control,
                        )
                    },
                )?;
                continue;
            }
            let schema = if matches!(item, ScalarExpr::QualifiedStar(_)) {
                &input
            } else {
                source
            };
            if !crate::semantics::visit_bound_projection_star_metadata_from(
                item,
                source,
                &input,
                &control,
                work,
                &mut |field| {
                    targets.push(
                        OwnedProjection {
                            expression: crate::semantics::star_field_expression(
                                schema,
                                field.name,
                                field.logical,
                                field.qualifier,
                                &control,
                            )?,
                            alias: Some(control.copy_text(field.name)?),
                        },
                        &control,
                    )
                },
            )
            .await?
            {
                targets.push(target, &control)?;
            }
        }
        install_targets(query, targets, &control)
    }
}

fn install_targets(
    query: MutableQueryPlan,
    targets: AnalysisVec<OwnedProjection>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<MutableQueryPlan, SQLError> {
    let RelationalPlan::QueryBlock(block) = &query.root else {
        unreachable!("query block")
    };
    let mut slots = AnalysisVec::new(control);
    for slot in group_slots(block) {
        if let Some(ScalarExpr::Literal(uqa_core::Value::Int(position))) = slot.in_block(block) {
            let target = usize::try_from(*position)
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|index| targets.get(index))
                .ok_or_else(|| {
                    super::error(
                        "42P10",
                        format!("GROUP BY position {position} is not in select list"),
                    )
                })?;
            slots.push(
                (slot, target.expression.copy_for_rewrite(control)?),
                control,
            )?;
        }
    }
    let mut query = query.replace_projections(targets.into_iter(), control)?;
    for (slot, value) in slots {
        query = query.map_scalar(slot, control, |_| Ok(value))?;
    }
    Ok(query)
}

type Targets = Option<AnalysisVec<super::super::fields::expansion::Field>>;

impl Preparation<'_, (), ()> {
    fn grouped_fields<'a, W: Work + Send>(
        &'a mut self,
        item: &'a ScalarExpr,
        input: &'a RowSchema,
        subqueries: &'a [crate::plan::QueryPlan],
        work: &'a mut W,
    ) -> Result<crate::construction::Read<'a, Result<Targets, SQLError>>, SQLError> {
        let owner = self.scope.control().capture();
        Ok(crate::construction::Read::with_constructor(
            owner.control(),
            || self.expand_fields(item, input, subqueries, work),
        )?)
    }
}
