//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Model work is expressed in the same row, predicate, sort and page
//! units used by relational paths. The host always charges a startup and
//! a row visit for each candidate, even for an empty final result.
use super::{
    invalid, AccessPath, AccessProposal, ModelArgument, ModelCostUnits, ModelCosts, ModelPlanning,
    ModelWork, ProductionVec, SQLError, SectionKind, SelectedModelAccess, WorkCost,
};
use crate::{cost_model::CostCoefficients, CostEstimator, OperatorKind};
use std::cmp::Ordering;
use uqa_core::memory::Produced;

pub(super) fn units() -> ModelCostUnits {
    let coefficient = CostCoefficients::default();
    let estimator = CostEstimator::new(coefficient);
    let unit = |kind| estimator.estimate_unary(kind, 1.).total();
    ModelCostUnits {
        sequential_row: unit(OperatorKind::TableScan),
        indexed_row: unit(OperatorKind::IndexScan),
        predicate: unit(OperatorKind::Filter),
        output: unit(OperatorKind::Project),
        sort: coefficient.sort_per_row_log,
    }
}

pub(super) fn compare(a: &SelectedModelAccess, b: &SelectedModelAccess) -> Ordering {
    let key = |access: &SelectedModelAccess| {
        (
            access.costs.total.get() + access.costs.sort.get(),
            access.costs.rescan.get(),
        )
    };
    let (left, left_rescan) = key(a);
    let (right, right_rescan) = key(b);
    left.total_cmp(&right)
        .then(left_rescan.total_cmp(&right_rescan))
        .then(a.path.cmp(&b.path))
        .then(a.predicate.cmp(&b.predicate))
        .then(a.revision.cmp(&b.revision))
        .then(a.payload.cmp(&b.payload))
}

fn costs(
    input: &ModelPlanning<'_>,
    path: &AccessPath,
    work: ModelWork,
    ordered: usize,
) -> Result<ModelCosts, SQLError> {
    let format = input
        .definition
        .model
        .format(input.definition.generations.format)
        .ok_or_else(|| invalid("undeclared operation format"))?;
    let section = format
        .sections
        .iter()
        .find(|section| section.id == path.section)
        .ok_or_else(|| invalid("undeclared path section"))?;
    if work.rows > work.candidates
        || path.maximum_rows.is_some_and(|max| work.rows > max)
        || work.startup == 0
        || work.rescan_startup == 0
    {
        return Err(invalid("inconsistent work or output count"));
    }
    let unit = input.units;
    let row = if section.kind == SectionKind::Index {
        unit.indexed_row
    } else {
        unit.sequential_row
    };
    let width = f64::from(section.key_bytes.get()) + f64::from(section.value_bytes.get());
    let startup = work.startup as f64 * unit.predicate;
    let residual = work.comparisons as f64 * unit.predicate;
    let visits = work.candidates as f64 * row;
    let transport = input.arguments.len() as f64 * unit.output;
    let memory = (work.memory_bytes as f64 + work.decoded_bytes as f64) / width * unit.output;
    let spill = work.spill_bytes as f64 / width * unit.sequential_row;
    let body = visits + residual + transport + work.rows as f64 * unit.output + memory + spill;
    let sort = if ordered == input.order.len() {
        0.0
    } else {
        CostEstimator::default()
            .estimate_unary(OperatorKind::Sort, work.rows as f64)
            .total()
    };
    Ok(ModelCosts {
        startup: WorkCost::new(startup)?,
        residual: WorkCost::new(residual)?,
        total: WorkCost::new(startup + body)?,
        sort: WorkCost::new(sort)?,
        rescan: WorkCost::new(work.rescan_startup as f64 * unit.predicate + body)?,
    })
}

pub(super) fn estimate(
    input: &ModelPlanning<'_>,
    path: &AccessPath,
    proposal: AccessProposal<'_>,
    work: ModelWork,
    properties: &super::properties::Key<'_>,
) -> Result<Produced<SelectedModelAccess>, SQLError> {
    let (order, order_memory) = super::order::derive(input, path)?.into_parts();
    let ordered = input
        .order
        .iter()
        .zip(&order)
        .take_while(|(a, b)| {
            a.position == b.key.position
                && a.descending == b.key.descending
                && (!b.nullable || a.nulls_first == b.key.nulls_first)
        })
        .count();
    let costs = costs(input, path, work, ordered)?;
    let control = input.control;
    let definition = input.definition;
    let (package, package_memory) = control.copy_text(definition.package)?.into_parts();
    let (semantic_revision, revision_memory) = control
        .copy_text(&definition.model.semantic_revision)?
        .into_parts();
    let (unique_key, key_memory) = properties.retain(control)?.into_parts();
    let (unique_column, column_memory) = if let Some(name) = properties.column {
        let (name, charge) = control.copy_text(name)?.into_parts();
        (Some(name), charge)
    } else {
        (None, control.empty_reservation())
    };
    let mut bytes = ProductionVec::new(*control);
    bytes.extend_from_slice(proposal.payload)?;
    let (payload, memory) = bytes.finish()?.into_parts();
    let mut unknown_arguments = 0;
    let mut outer_arguments = 0;
    let mut expression_arguments = 0;
    for argument in input.arguments {
        match argument {
            ModelArgument::Parameter => unknown_arguments += 1,
            ModelArgument::Expression => expression_arguments += 1,
            ModelArgument::Outer => outer_arguments += 1,
            ModelArgument::Known(_) => {}
        }
    }
    Ok(control.finish(
        SelectedModelAccess {
            search_steps: definition.model.limits.steps,
            unique_key,
            unique_column,
            maximum_rows: path.maximum_rows,
            generations: definition.generations,
            package,
            semantic_revision,
            path: path.id,
            predicate: proposal.predicate,
            revision: proposal.revision,
            payload,
            work,
            costs,
            unknown_arguments,
            outer_arguments,
            expression_arguments,
            order,
            ordered_prefix: u32::try_from(ordered).map_err(|_| invalid("ordering prefix"))?,
        },
        control.combine(
            control.combine(
                control.combine(order_memory, memory),
                control.combine(key_memory, column_memory),
            ),
            control.combine(package_memory, revision_memory),
        ),
    )?)
}
