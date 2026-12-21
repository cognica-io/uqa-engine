//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Install field selections after every scalar input in a list has consumed its original analysis address.

use super::{
    field, CommandPlan, Memory, MetadataObserver, ProductionControl, ProjectionPlan, QueryPlan,
    RelationalPlan, Result, Work,
};
use crate::{
    construction::ProducedItems,
    plan::mutable::{
        projections::{OwnedProjectionIter, ProjectionVector},
        values::{OwnedRows, OwnedValueRow},
        Copying,
    },
    type_resolution::field_selection::expansion_base,
    ScalarExpr,
};
use uqa_core::memory::ProductionVec;

pub(super) fn query<W: Work>(
    query: &mut QueryPlan,
    memory: Memory<'_>,
    observer: &mut impl MetadataObserver<W>,
    control: &ProductionControl<'_>,
) -> Result<()> {
    let root = field(memory, "root");
    match &mut query.root {
        RelationalPlan::QueryBlock(block) => projections(
            &mut block.projections,
            field(root, "block"),
            "projections",
            observer,
            control,
        ),
        RelationalPlan::Values { rows, .. } => values(rows, root, observer, control),
        RelationalPlan::SetOp { .. } => Ok(()),
    }
}

pub(super) fn command<W: Work>(
    command: &mut CommandPlan,
    memory: Memory<'_>,
    observer: &mut impl MetadataObserver<W>,
    control: &ProductionControl<'_>,
) -> Result<()> {
    let mut body;
    let returning = match command {
        CommandPlan::Insert(plan) => {
            body = field(memory, "value0");
            values(&mut plan.rows, body.as_deref_mut(), observer, control)?;
            &mut plan.returning
        }
        CommandPlan::Delete(plan) => {
            body = field(memory, "value0");
            &mut plan.returning
        }
        CommandPlan::Update(plan) => {
            body = field(memory, "value0");
            &mut plan.returning
        }
        CommandPlan::Merge(plan) => {
            body = field(memory, "value0");
            for (index, clause) in plan.when_clauses.iter_mut().enumerate() {
                control.check()?;
                if let crate::plan::MergeWhenPlan::InsertNotMatched { values, .. } = clause {
                    let memory = field(body.as_deref_mut(), "when_clauses")
                        .and_then(|clauses| clauses.item_mut(index).as_mut());
                    merge_values(values, memory, observer, control)?;
                }
            }
            &mut plan.returning
        }
        _ => return Ok(()),
    };
    projections(returning, body, "returning", observer, control)
}

fn projections<W: Work>(
    list: &mut Vec<ProjectionPlan>,
    mut memory: Memory<'_>,
    slot: &'static str,
    observer: &mut impl MetadataObserver<W>,
    control: &ProductionControl<'_>,
) -> Result<()> {
    for projection in list.iter() {
        control.check()?;
        if expansion_base(&projection.expr).is_some() {
            let original = OwnedProjectionIter {
                projections: std::mem::take(list).into_iter(),
                memory: memory
                    .as_deref_mut()
                    .and_then(|owner| owner.field_mut(slot).take()),
                index: 0,
            };
            let expanded =
                ProjectionVector::new(expand_list(original, observer, control)?, control)?;
            *list = expanded.projections;
            if let Some(owner) = memory {
                *owner.field_mut(slot) = expanded.memory;
            }
            break;
        }
    }
    Ok(())
}

pub(super) fn values<W: Work>(
    rows: &mut Vec<Vec<ScalarExpr>>,
    mut memory: Memory<'_>,
    observer: &mut impl MetadataObserver<W>,
    control: &ProductionControl<'_>,
) -> Result<()> {
    for expression in rows.iter().flatten() {
        control.check()?;
        if expansion_base(expression).is_some() {
            let input = OwnedRows {
                rows: std::mem::take(rows),
                memory: memory
                    .as_deref_mut()
                    .and_then(|owner| owner.field_mut("rows").take()),
            };
            let (expanded, new_memory) =
                input.map_columns(control, |row| expand_list(row, observer, control))?;
            *rows = expanded;
            if let Some(owner) = memory {
                *owner.field_mut("rows") = new_memory;
            }
            break;
        }
    }
    Ok(())
}

fn merge_values<W: Work>(
    values: &mut Vec<ScalarExpr>,
    mut memory: Memory<'_>,
    observer: &mut impl MetadataObserver<W>,
    control: &ProductionControl<'_>,
) -> Result<()> {
    for expression in values.iter() {
        control.check()?;
        if expansion_base(expression).is_some() {
            let row = OwnedValueRow::take(
                values,
                memory
                    .as_deref_mut()
                    .and_then(|owner| owner.field_mut("values").take()),
            );
            let expanded = expand_list(row, observer, control)?;
            if let Some(mut copying) = Copying::for_rewrite(*control) {
                *values = copying.map(expanded, Copying::take_scalar)?;
                *memory.expect("MERGE values owner").field_mut("values") =
                    Some(copying.into_rewrite_memory());
            } else {
                *values = expanded
                    .map(|item| {
                        Ok(item
                            .finish(control)?
                            .into_uncontrolled()
                            .expect("ordinary MERGE value"))
                    })
                    .collect::<Result<_>>()?;
            }
            break;
        }
    }
    Ok(())
}

/// Inspect the original scalar address before consuming the corresponding allocation.
trait Targets: Iterator {
    fn expression(&self) -> Option<&ScalarExpr>;
    fn field(projection: crate::plan::OwnedProjection) -> Self::Item;
}

impl Targets for OwnedProjectionIter {
    fn expression(&self) -> Option<&ScalarExpr> {
        self.projections
            .as_slice()
            .first()
            .map(|target| &target.expr)
    }
    fn field(projection: Self::Item) -> Self::Item {
        projection
    }
}

impl Targets for OwnedValueRow {
    fn expression(&self) -> Option<&ScalarExpr> {
        self.next_expression()
    }
    fn field(projection: crate::plan::OwnedProjection) -> Self::Item {
        projection.expression
    }
}

fn expand_list<W: Work, T: Targets>(
    mut input: T,
    observer: &mut impl MetadataObserver<W>,
    control: &ProductionControl<'_>,
) -> Result<ProducedItems<T::Item>> {
    let mut output = ProductionVec::new(*control);
    while let Some(current) = input.expression() {
        let fields = observer.expanded_fields(current, control)?;
        let item = input.next().expect("original list element");
        if let Some(fields) = fields {
            for field in ProducedItems::from_produced(fields) {
                output
                    .push_produced(control.finish(T::field(field), control.empty_reservation())?)?;
            }
        } else {
            output.push_produced(control.finish(item, control.empty_reservation())?)?;
        }
    }
    Ok(ProducedItems::from_produced(output.finish()?))
}
