//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain each estimate from the original lexical traversal without replanning children.

use super::{CommandPlan, PlanCost, QueryPlan, SourcePlan};
use std::cell::{Cell, RefCell};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::plan::JoinExecutionStrategy;
use uqa_sql::result::explain::{JoinAccess, JoinInput};
use uqa_sql::SQLError;

mod order;

/// Borrow the exact input whose cost was computed; callers never reconstruct its scope from a display name.
#[derive(Debug, Clone, Copy)]
pub enum PlanCostInput<'a> {
    Query(&'a QueryPlan),
    Source(&'a SourcePlan),
    Command(&'a CommandPlan),
}

/// Parent indices precede their children. Costs describe one invocation before an enclosing consumer applies its multiplicity.
#[derive(Debug, Clone, Copy)]
pub struct PlanCostNode<'a> {
    pub parent: Option<usize>,
    pub input: PlanCostInput<'a>,
    pub cost: PlanCost,
    /// Estimated width of the physical projection, including any additional sort keys.
    pub projected_width: Option<u64>,
}

/// The admitted buffer borrows immutable plan inputs and owns its complete retention allowance.
#[derive(Debug)]
pub struct PlanCostTree<'a> {
    pub root: PlanCost,
    pub(crate) scan: Option<ScanStages>,
    pub nodes: Produced<Vec<PlanCostNode<'a>>>,
}

impl PlanCostTree<'_> {
    /// Join inputs use the same preorder as the captured sources beneath the
    /// query root. A scan may display its whole tuple while its parent needs
    /// only a subset of those attributes for the join.
    pub(super) fn project_join_inputs(
        mut self,
        catalog: &dyn crate::SourceStatistics,
        inputs: &[JoinInput],
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let missing = || SQLError::Internal("join projection has no matching cost node".into());
        let [_, sources @ ..] = self.nodes.as_slice() else {
            return Err(missing());
        };
        if inputs.len() != sources.len() {
            return Err(missing());
        }
        let mut heaps = ProductionVec::new(*control);
        heaps.reserve(inputs.len())?;
        for node in sources {
            control.check()?;
            let columns = match node.input {
                PlanCostInput::Source(SourcePlan::Table { name, .. }) => {
                    catalog.heap_columns(name)?
                }
                PlanCostInput::Source(SourcePlan::Join { .. }) => None,
                _ => return Err(missing()),
            };
            heaps.push_produced(control.finish(columns, control.empty_reservation())?)?;
        }
        let mut widths = ProductionVec::new(*control);
        widths.reserve(inputs.len())?;
        for input in inputs {
            let fields = input.layout.iter().map(|field| {
                let heap = heaps.get(field.source).and_then(Option::as_ref);
                let column = heap.and_then(|heap| heap.columns.get(field.attribute));
                let width = heap
                    .zip(column)
                    .and_then(|(heap, column)| heap.statistics.local_average_width(&column.name));
                (width, column.map(|column| &column.ty))
            });
            widths.push_copy(crate::cardinality::projected_width(fields, control)?)?;
        }
        let (mut nodes, memory) = self.nodes.into_parts();
        nodes[0].projected_width = widths.first().copied();
        for (node, width) in nodes[1..].iter_mut().zip(widths.iter()) {
            node.projected_width = Some(*width);
        }
        self.nodes = control.finish(nodes, memory)?;
        Ok(self)
    }
}

/// Physical work at each boundary before a parent consumes its input.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ScanStages {
    pub input: PlanCost,
    pub operation: Option<PlanCost>,
    pub sorted: Option<PlanCost>,
    pub locked: Option<PlanCost>,
}

pub(super) struct Capture<'p, 'c> {
    pub(super) scan: Cell<Option<ScanStages>>,
    nodes: RefCell<ProductionVec<'c, PlanCostNode<'p>>>,
    parent: Cell<Option<usize>>,
    joins: Option<&'c [JoinInput]>,
    control: ProductionControl<'c>,
}

impl<'p, 'c> Capture<'p, 'c> {
    pub(super) fn new(control: ProductionControl<'c>, joins: Option<&'c [JoinInput]>) -> Self {
        Self {
            scan: Cell::new(None),
            nodes: RefCell::new(ProductionVec::new(control)),
            parent: Cell::new(None),
            joins,
            control,
        }
    }

    /// A retained strategy can lose its supporting key. Physical join inputs
    /// follow the captured sources in SQL preorder, after the query root.
    pub(super) fn join_strategy(
        capture: Option<&Self>,
        retained: JoinExecutionStrategy,
    ) -> Result<JoinExecutionStrategy, SQLError> {
        let Some(inputs) = capture.and_then(|state| state.joins) else {
            return Ok(retained);
        };
        let current = Self::parent(capture)
            .and_then(|index| index.checked_sub(1))
            .and_then(|index| inputs.get(index));
        match current.map(|input| &input.access) {
            Some(JoinAccess::Join { strategy, .. }) => Ok(*strategy),
            _ => Err(SQLError::Internal(
                "join cost has no matching physical input".into(),
            )),
        }
    }

    pub(super) fn finish(self, root: PlanCost) -> Result<PlanCostTree<'p>, SQLError> {
        Ok(PlanCostTree {
            root,
            scan: self.scan.into_inner(),
            nodes: order::preorder(self.nodes.into_inner().finish()?, self.control)?,
        })
    }

    pub(super) fn parent(capture: Option<&Self>) -> Option<usize> {
        capture.and_then(|capture| capture.parent.get())
    }

    pub(super) fn at_parent(
        capture: Option<&Self>,
        parent: Option<usize>,
        estimate: impl FnOnce() -> Result<PlanCost, SQLError>,
    ) -> Result<PlanCost, SQLError> {
        let Some(capture) = capture else {
            return estimate();
        };
        let previous = capture.parent.replace(parent);
        let _scope = ParentScope {
            parent: &capture.parent,
            previous,
        };
        estimate()
    }

    /// Only a resolved physical table reaches this boundary. Its parent owns the projection, including any output aliases.
    pub(super) fn table_widths(
        &self,
        source: &dyn crate::SourceStatistics,
        layout: Option<(&uqa_sql::result::explain::ScanLayout, &uqa_sql::RowSchema)>,
    ) -> Result<(), SQLError> {
        use uqa_sql::plan::RelationalPlan;
        let mut retained = self.nodes.borrow_mut();
        let nodes = retained.as_mut_slice();
        let Some(scan) = self.parent.get() else {
            return Ok(());
        };
        let Some(parent) = nodes[scan].parent else {
            return Ok(());
        };
        let PlanCostInput::Query(query) = nodes[parent].input else {
            return Ok(());
        };
        let RelationalPlan::QueryBlock(block) = &query.root else {
            return Ok(());
        };
        let Some(SourcePlan::Table {
            name,
            column_aliases,
            bound_columns,
            ..
        }) = &block.from
        else {
            return Ok(());
        };
        let Some(crate::cardinality::HeapColumns {
            columns,
            statistics,
            ..
        }) = source.heap_columns(name)?
        else {
            return Ok(());
        };
        let layout = layout.filter(|_| parent == 0);
        if statistics.is_empty() && layout.is_none() {
            return Ok(());
        }
        let fields = uqa_sql::semantics::bound_source_fields_with_control(
            columns.iter().map(|column| column.name.as_str()),
            bound_columns.as_deref(),
            None,
            &self.control,
        )?;
        if let Some((layout, result)) = layout {
            let width = scan_width(
                layout,
                result,
                &fields,
                &statistics,
                !block.locking.is_empty(),
                &self.control,
            )?;
            nodes[parent].projected_width = Some(width);
            let scan_width =
                scan_input_width(layout, width, &fields, &columns, &statistics, &self.control)?;
            nodes[scan].projected_width = Some(scan_width);
            return Ok(());
        }
        let mut width = Some(0u64);
        let mut collect = |name: &str| -> Result<(), SQLError> {
            self.control.check()?;
            width = match (width, statistics.local_average_width(name)) {
                (Some(bytes), Some(add)) => Some(bytes.checked_add(add).ok_or_else(|| {
                    SQLError::Internal("EXPLAIN estimated row width overflow".into())
                })?),
                _ => None,
            };
            Ok(())
        };
        for projection in &block.projections {
            use uqa_sql::ScalarExpr;
            let star = match &projection.expr {
                ScalarExpr::Star => true,
                ScalarExpr::QualifiedStar(qualifier) => {
                    block.from.as_ref().and_then(SourcePlan::visible_qualifier)
                        == Some(qualifier.as_str())
                }
                _ => false,
            };
            if star {
                // The single physical range owns these ordinals even if analysis
                // has released the expression schema. A stored star keeps its
                // original slots, regardless of later additions to the heap.
                for field in fields.iter() {
                    collect(field)?;
                }
            } else if let Some(field) = crate::cardinality::scalar_column(&projection.expr) {
                let physical =
                    uqa_sql::semantics::range_alias_field(field, column_aliases, &fields)
                        .unwrap_or(field);
                collect(physical)?;
            } else {
                return Ok(());
            }
        }
        nodes[parent].projected_width = width;
        nodes[scan].projected_width = width;
        Ok(())
    }

    pub(super) fn node(
        capture: Option<&Self>,
        input: PlanCostInput<'p>,
        estimate: impl FnOnce() -> Result<PlanCost, SQLError>,
    ) -> Result<PlanCost, SQLError> {
        let Some(capture) = capture else {
            return estimate();
        };
        capture.control.check()?;
        let parent = capture.parent.get();
        let index = {
            let mut nodes = capture.nodes.borrow_mut();
            let index = nodes.len();
            nodes.push_copy(PlanCostNode {
                parent,
                input,
                cost: PlanCost::default(),
                projected_width: None,
            })?;
            index
        };
        capture.parent.set(Some(index));
        let _scope = ParentScope {
            parent: &capture.parent,
            previous: parent,
        };
        let cost = estimate()?;
        capture.control.check()?;
        capture.nodes.borrow_mut().as_mut_slice()[index].cost = cost;
        Ok(cost)
    }
}

fn scan_input_width(
    layout: &uqa_sql::result::explain::ScanLayout,
    width: u64,
    fields: &[&str],
    columns: &[uqa_sql::ast::ColumnDef],
    statistics: &crate::cardinality::ColumnStatistics,
    control: &ProductionControl<'_>,
) -> Result<u64, SQLError> {
    match &layout.aggregate_input {
        Some(slots) => crate::cardinality::projected_width(
            slots.iter().map(|&i| {
                let field = fields.get(i);
                let sample = field.and_then(|name| statistics.local_average_width(name));
                let ty = field
                    .and_then(|name| columns.iter().find(|column| column.name == **name))
                    .map(|column| &column.ty);
                (sample, ty)
            }),
            control,
        ),
        None => Ok(width),
    }
}

fn scan_width(
    layout: &uqa_sql::result::explain::ScanLayout,
    result: &uqa_sql::RowSchema,
    fields: &[&str],
    statistics: &crate::cardinality::ColumnStatistics,
    locked: bool,
    control: &ProductionControl<'_>,
) -> Result<u64, SQLError> {
    if layout.output.len() != result.len() {
        return Err(SQLError::Internal(
            "EXPLAIN scan and result layouts differ".into(),
        ));
    }
    let sample = |position: Option<usize>| {
        position
            .and_then(|i| fields.get(i))
            .and_then(|name| statistics.local_average_width(name))
    };
    let visible = layout
        .output
        .iter()
        .zip(result.column_types())
        .map(|(position, ty)| (sample(*position), ty.as_ref()));
    let extra = layout
        .extra
        .iter()
        .map(|key| (sample(key.column), key.ty.as_ref()));
    let row_mark = locked.then(|| {
        (
            None,
            Some(uqa_sql::schema::columns::SystemAttribute::TupleLocation.column_type()),
        )
    });
    crate::cardinality::projected_width(visible.chain(extra).chain(row_mark), control)
}

struct ParentScope<'a> {
    parent: &'a Cell<Option<usize>>,
    previous: Option<usize>,
}

impl Drop for ParentScope<'_> {
    fn drop(&mut self) {
        self.parent.set(self.previous);
    }
}

#[cfg(test)]
mod tests;
