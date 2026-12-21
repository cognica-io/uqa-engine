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
    (!block.grouping_sets.is_empty() && block.grouping_targets.is_empty())
        || (!block.group_by.is_empty() || !block.grouping_sets.is_empty())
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
        let query = query.replace_projections(targets.into_iter(), &control)?;
        install_targets(query, self.routines, &input, &params, &control)
    }
}

fn install_targets(
    query: MutableQueryPlan,
    routines: &dyn crate::routines::RoutineResolution,
    input: &RowSchema,
    params: &[crate::SQLParam],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<MutableQueryPlan, SQLError> {
    use uqa_core::memory::ProductionVec;
    let RelationalPlan::QueryBlock(block) = &query.root else {
        unreachable!("query block")
    };
    let mut slots = AnalysisVec::new(control);
    let mut refs = ProductionVec::new(*control);
    refs.reserve(block.grouping_sets.len())?;
    for set in &block.grouping_sets {
        let mut keys = ProductionVec::new(*control);
        keys.reserve(set.len())?;
        for expression in set {
            control.check()?;
            let target = crate::semantics::grouping_sets::target_position(
                routines,
                expression,
                &block.projections,
                input,
                params,
                control,
            )?;
            keys.push_copy(target)?;
        }
        refs.push_produced(keys.finish()?)?;
    }
    let refs = refs.finish()?;
    for slot in group_slots(block) {
        let target = ordinal(
            slot.in_block(block).expect("group key"),
            block.projections.len(),
        )?;
        if let Some(index) = target {
            slots.push(
                (
                    slot,
                    block.projections[index].expr.copy_for_rewrite(control)?,
                ),
                control,
            )?;
        }
    }
    let mut query = query;
    for (slot, value) in slots {
        query = query.map_scalar(slot, control, |_| Ok(value))?;
    }
    query.set_grouping_targets(refs, control)
}

use crate::semantics::grouping_sets::ordinal;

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
