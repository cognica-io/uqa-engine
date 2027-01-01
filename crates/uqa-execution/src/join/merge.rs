//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Merge a sorted SQL left input with an ascending unique index on the right.
//! The index is the physical outer input. Once the sort ends, the index tail
//! is never consumed. Equal keys on the sorted input reuse the same index row.

use crate::physical::{construction::OperatorBuild, demand::PendingRows};
use crate::query::diagnostics::QueryDiagnostics;
use crate::relational::{SortComparisonDomain, SortKeyRef};
use crate::{
    Batch, ExecError, ExecResult, ExternalSort, PhysicalOperator, PhysicalRow, RowSchema,
    RowSchemaExecution, ScalarExpr, SharedExpressionEvaluator,
};
use std::cmp::Ordering;
use uqa_core::memory::{MemoryReservation, OwnedProductionControl, ProductionControl};
use uqa_sql::{ast::JoinKind, SQLError};

struct Input<'a> {
    operator: Box<dyn PhysicalOperator + 'a>,
    position: usize,
    pending: PendingRows,
}

impl<'a> Input<'a> {
    fn new(operator: Box<dyn PhysicalOperator + 'a>, position: usize) -> Self {
        Self {
            operator,
            position,
            pending: PendingRows::default(),
        }
    }

    fn pull(&mut self) -> ExecResult<Option<PhysicalRow>> {
        self.pending.next_row(self.operator.as_mut(), true)
    }
}

pub(crate) struct MergeKey<'a> {
    sorted: SortKeyRef<'a>,
    left: usize,
    right: usize,
    collation: u32,
}

impl<'e> MergeKey<'e> {
    pub(crate) fn select(
        left: &dyn PhysicalOperator,
        right: &dyn PhysicalOperator,
        expr: &'e ScalarExpr,
        indexed: &ScalarExpr,
        collation: Option<u32>,
    ) -> Option<Self> {
        use uqa_sql::catalog::collations::{
            builtin_collation_order, BuiltinCollationOrder, DEFAULT_COLLATION_OID,
        };
        if collation.is_some_and(|oid| {
            !matches!(
                builtin_collation_order(oid),
                Some(BuiltinCollationOrder::Bytes)
            )
        }) {
            return None;
        }
        let required = SortKeyRef {
            expr: indexed,
            descending: false,
            nulls_first: None,
        }
        .physical_order(right.row_schema())?;
        if !crate::ordering_satisfies(right.output_ordering(), std::slice::from_ref(&required)) {
            return None;
        }
        let sorted = SortKeyRef {
            expr,
            descending: false,
            nulls_first: None,
        };
        Some(Self {
            left: sorted.physical_order(left.row_schema())?.position,
            right: required.position,
            sorted,
            collation: collation.unwrap_or(DEFAULT_COLLATION_OID as u32),
        })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "retain both join inputs and observe the sort in the enclosing join slot"
    )]
    pub(crate) fn build<'a>(
        self,
        left: Box<dyn PhysicalOperator + 'a>,
        right: Box<dyn PhysicalOperator + 'a>,
        kind: JoinKind,
        evaluator: SharedExpressionEvaluator<'a>,
        work_mem: usize,
        diagnostics: &'a QueryDiagnostics,
        slot: Option<usize>,
        observation: Option<&crate::query::measurement::ScanObservation>,
        control: &ProductionControl<'_>,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        let (left, right, (schema, memory)) = OperatorBuild::pair(left, right, |left, right| {
            control.check()?;
            let memory = control.reserve(size_of::<MergeJoin<'_>>())?;
            super::presence::join_inputs(left, right, kind, control)?;
            let schema = RowSchema::join_borrowed_columns_with_control(
                left.row_schema(),
                right.row_schema(),
                [],
                control,
            )?;
            left.attach(|input| {
                let mut sort = ExternalSort::new_with_control(
                    input,
                    [self.sorted],
                    evaluator,
                    None,
                    work_mem,
                    SortComparisonDomain::SQLOrdering,
                    control,
                )?;
                sort.observe_method(observation);
                diagnostics.observe_join_sort(sort, slot)
            })?;
            Ok((schema, memory))
        })?;
        let nulls = (kind == JoinKind::Left)
            .then(|| PhysicalRow::nulls(right.row_schema().physical_width()));
        Ok(Box::new(MergeJoin {
            left: Input::new(left, self.left),
            right: Input::new(right, self.right),
            collation: self.collation,
            nulls,
            schema,
            state: State::Start,
            resources: control.capture(),
            _memory: memory,
        }))
    }
}

enum State {
    Start,
    Matched(PhysicalRow),
    Ahead(Option<PhysicalRow>),
    Done,
}

struct MergeJoin<'a> {
    left: Input<'a>,
    right: Input<'a>,
    collation: u32,
    nulls: Option<PhysicalRow>,
    schema: RowSchema,
    state: State,
    resources: OwnedProductionControl,
    _memory: Option<MemoryReservation>,
}

impl MergeJoin<'_> {
    fn compare(&self, left: &PhysicalRow, right: &PhysicalRow) -> ExecResult<Option<Ordering>> {
        let lhs = self.left.operator.row_schema().view(left);
        let rhs = self.right.operator.row_schema().view(right);
        let (Some(a), Some(b)) = (
            lhs.value_at(self.left.position),
            rhs.value_at(self.right.position),
        ) else {
            return Err(ExecError::Other("merge input omitted its key".into()));
        };
        if matches!(a, uqa_core::Value::Null) || matches!(b, uqa_core::Value::Null) {
            return Ok(None);
        }
        Ok(Some(
            uqa_sql::expr::compare_selected_grouping_values_with_catalog_and_collation(
                a,
                b,
                rhs.column_type(self.right.position),
                self.collation,
                &self.resources.control(),
                None,
            )?,
        ))
    }

    fn pull(&mut self) -> ExecResult<Option<PhysicalRow>> {
        let mut outer = match std::mem::replace(&mut self.state, State::Done) {
            State::Done => return Ok(None),
            State::Start => self.right.pull()?,
            State::Ahead(row) => row,
            State::Matched(row) => {
                // Advance the physical outer input before checking the next inner key.
                // Retain the matching row for duplicate inner keys.
                self.right
                    .pending
                    .prefetch(self.right.operator.as_mut(), true)?;
                Some(row)
            }
        };
        while outer.is_some() || self.nulls.is_some() {
            self.resources.control().check()?;
            let Some(left) = self.left.pull()? else { break };
            while let Some(right) = outer.as_ref() {
                self.resources.control().check()?;
                match self.compare(&left, right)? {
                    Some(Ordering::Greater) => outer = self.right.pull()?,
                    Some(Ordering::Equal) => {
                        let row = PhysicalRow::concat_left_owned(left, right);
                        self.state = State::Matched(outer.expect("matched outer row"));
                        return Ok(Some(row));
                    }
                    Some(Ordering::Less) | None => break,
                }
            }
            if let Some(nulls) = &self.nulls {
                self.state = State::Ahead(outer);
                return Ok(Some(PhysicalRow::concat_left_owned(left, nulls)));
            }
        }
        Ok(None)
    }
}

impl PhysicalOperator for MergeJoin<'_> {
    fn row_schema(&self) -> &RowSchema {
        &self.schema
    }

    fn open(&mut self) -> ExecResult<()> {
        self.state = State::Start;
        self.left.pending.clear();
        self.right.pending.clear();
        self.right.operator.open()?;
        self.left.operator.open()
    }

    fn next(&mut self) -> ExecResult<Option<Batch>> {
        Ok(self
            .pull()?
            .map(|row| Batch::from_physical_rows(self.schema.clone(), vec![row])))
    }

    fn close(&mut self) -> ExecResult<()> {
        self.state = State::Done;
        self.left.pending.clear();
        self.right.pending.clear();
        crate::physical::with_cleanup(
            self.left.operator.close(),
            self.right.operator.close(),
            "close ordered merge input",
        )
    }
}
