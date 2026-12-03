//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Streaming zip-longest execution for `ROWS FROM` function groups.

use std::collections::VecDeque;

use crate::{
    Batch, ExecError, ExecResult, PhysicalOperator, PhysicalRow, RowSchema, DEFAULT_BATCH_SIZE,
};
use uqa_core::memory::{MemoryReservation, ProductionControl, ProductionVec};
use uqa_core::Value;
use uqa_sql::ast::ColumnType;
use uqa_sql::SQLError;

// Unopened members can carry their prepared description in the slot later used for pending rows.
enum MemberRows<M> {
    Unopened(M),
    Pending(VecDeque<PhysicalRow>),
}

impl<M> MemberRows<M> {
    fn pending(&mut self) -> &mut VecDeque<PhysicalRow> {
        if let Self::Pending(rows) = self {
            return rows;
        }
        *self = Self::Pending(VecDeque::new());
        let Self::Pending(rows) = self else {
            unreachable!()
        };
        rows
    }
}

struct RowsFromChild<'a, M> {
    operator: Box<dyn PhysicalOperator + 'a>,
    rows: MemberRows<M>,
    exhausted: bool,
}

/// Pull one row from every member for each output position. Shorter members
/// contribute NULLs after exhaustion, matching `PostgreSQL`'s `ROWS FROM`
/// zip-and-pad contract without materialising any complete member result.
pub struct RowsFromOperator<'a, M: Send = ()> {
    children: Vec<RowsFromChild<'a, M>>,
    schema: RowSchema,
    ordinality: bool,
    next_ordinality: i64,
    closed: bool,
    exhausted: bool,
    _memory: Option<MemoryReservation>,
}

impl<'a> RowsFromOperator<'a> {
    pub fn new(operators: Vec<Box<dyn PhysicalOperator + 'a>>, ordinality: bool) -> Self {
        let mut operators = operators.into_iter();
        Self::from_members(
            operators.len(),
            ordinality,
            None,
            &ProductionControl::uncontrolled(),
            |_| Ok(operators.next().expect("one operator per ROWS FROM member")),
        )
        .expect("ordinary ROWS FROM construction")
    }

    /// Initialize members in SQL order. A cached description shares its existing layout on subsequent outer rows.
    pub(crate) fn from_members(
        count: usize,
        ordinality: bool,
        saved_schema: Option<&RowSchema>,
        control: &ProductionControl<'_>,
        mut initialize: impl FnMut(usize) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError>,
    ) -> Result<Self, SQLError> {
        Self::from_described_members(count, ordinality, saved_schema, control, |index| {
            Ok((initialize(index)?, ()))
        })
    }
}

impl<'a, M: Send> RowsFromOperator<'a, M> {
    /// Each unopened child owns its description until the output layout has been admitted.
    pub(crate) fn from_described_members(
        count: usize,
        ordinality: bool,
        saved_schema: Option<&RowSchema>,
        control: &ProductionControl<'_>,
        mut initialize: impl FnMut(usize) -> Result<(Box<dyn PhysicalOperator + 'a>, M), SQLError>,
    ) -> Result<Self, SQLError> {
        debug_assert!(count != 0);
        let mut children = ProductionVec::new(*control);
        children.reserve(count)?;
        let (children, buffer) = children.finish()?.into_parts();
        let memory = control.combine(buffer, control.reserve(size_of::<Self>())?);
        let first = (count != 0).then(|| initialize(0)).transpose()?;
        let schema = match (saved_schema, &first) {
            (Some(saved), _) => saved.clone(),
            (None, Some((first, _))) => first.row_schema().clone(),
            (None, None) => RowSchema::empty_with_control(control)?,
        };
        let mut group = Self {
            children,
            schema,
            ordinality,
            next_ordinality: 1,
            closed: false,
            exhausted: false,
            _memory: memory,
        };
        if let Some(first) = first {
            group.push_member(first);
        }
        let prepared = (|| {
            for index in 1..count {
                control.check()?;
                group.push_member(initialize(index)?);
            }
            if saved_schema.is_none() {
                for child in group.children.iter().skip(1) {
                    group.schema = RowSchema::join_with_control(
                        &group.schema,
                        child.operator.row_schema(),
                        [],
                        control,
                    )?;
                }
                if ordinality {
                    let ordinal = RowSchema::with_column_metadata_with_control(
                        None,
                        [("ordinality", Some(&ColumnType::BigInteger), None)],
                        control,
                    )?;
                    group.schema =
                        RowSchema::join_with_control(&group.schema, &ordinal, [], control)?;
                }
            }
            debug_assert_eq!(
                group.schema.len(),
                group
                    .children
                    .iter()
                    .map(|child| child.operator.row_schema().len())
                    .sum::<usize>()
                    + usize::from(ordinality)
            );
            control.check()?;
            Ok::<(), SQLError>(())
        })();
        match prepared {
            Ok(()) => Ok(group),
            Err(error) => Err(group.construction_error(error)),
        }
    }

    pub(crate) fn descriptions(&self) -> impl ExactSizeIterator<Item = &M> {
        self.children.iter().map(|child| match &child.rows {
            MemberRows::Unopened(description) => description,
            MemberRows::Pending(_) => {
                unreachable!("descriptions are available during construction")
            }
        })
    }

    pub(crate) fn finish_construction<T>(
        mut self,
        prepare: impl FnOnce(&Self) -> Result<T, SQLError>,
    ) -> Result<(Self, T), SQLError> {
        match prepare(&self) {
            Ok(value) => {
                for child in &mut self.children {
                    child.rows.pending();
                }
                Ok((self, value))
            }
            Err(error) => Err(self.construction_error(error)),
        }
    }

    fn construction_error(&mut self, error: SQLError) -> SQLError {
        match self.close() {
            Ok(()) => error,
            Err(cleanup) => error.with_cleanup(
                crate::physical::physical_exec_error(cleanup),
                "close ROWS FROM members after construction failure",
            ),
        }
    }

    fn push_member(&mut self, (operator, description): (Box<dyn PhysicalOperator + 'a>, M)) {
        self.children.push(RowsFromChild {
            operator,
            rows: MemberRows::Unopened(description),
            exhausted: false,
        });
    }

    fn next_child_row(
        child: &mut RowsFromChild<'a, M>,
        demanded: bool,
    ) -> ExecResult<Option<PhysicalRow>> {
        let pending = child.rows.pending();
        loop {
            if let Some(row) = pending.pop_front() {
                return Ok(Some(row));
            }
            if child.exhausted {
                return Ok(None);
            }
            match if demanded {
                child
                    .operator
                    .next_with_demand(crate::physical::demand::ONE)?
            } else {
                child.operator.next()?
            } {
                Some(batch) => pending.extend(batch.rows),
                None => child.exhausted = true,
            }
        }
    }

    fn close_children(&mut self) -> ExecResult<()> {
        let mut result = Ok(());
        for child in &mut self.children {
            child.rows.pending().clear();
            child.exhausted = true;
            result = crate::physical::with_cleanup(
                result,
                child.operator.close(),
                "close ROWS FROM member",
            );
        }
        result
    }
}

impl<M: Send> Drop for RowsFromOperator<'_, M> {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

impl<M: Send> PhysicalOperator for RowsFromOperator<'_, M> {
    fn row_schema(&self) -> &RowSchema {
        &self.schema
    }

    fn estimated_cardinality(&self) -> Option<u64> {
        self.children
            .iter()
            .filter_map(|child| child.operator.estimated_cardinality())
            .max()
    }

    fn backward_scan_support(&self) -> crate::BackwardScanSupport {
        crate::BackwardScanSupport::Materialize
    }

    fn open(&mut self) -> ExecResult<()> {
        self.next_ordinality = 1;
        self.exhausted = false;
        self.closed = false;
        for position in 0..self.children.len() {
            self.children[position].rows.pending().clear();
            self.children[position].exhausted = false;
            if let Err(open_error) = self.children[position].operator.open() {
                return crate::physical::with_cleanup(
                    Err(open_error),
                    self.close(),
                    "close ROWS FROM after open failure",
                );
            }
        }
        Ok(())
    }

    fn next(&mut self) -> ExecResult<Option<Batch>> {
        self.pull(DEFAULT_BATCH_SIZE, false)
    }
    fn next_with_demand(&mut self, rows: std::num::NonZeroUsize) -> ExecResult<Option<Batch>> {
        self.pull(rows.get().min(DEFAULT_BATCH_SIZE), true)
    }

    fn close(&mut self) -> ExecResult<()> {
        self.exhausted = true;
        if std::mem::replace(&mut self.closed, true) {
            Ok(())
        } else {
            self.close_children()
        }
    }
}

impl<M: Send> RowsFromOperator<'_, M> {
    fn pull(&mut self, rows: usize, demanded: bool) -> ExecResult<Option<Batch>> {
        if self.exhausted {
            return Ok(None);
        }
        let mut output = Vec::with_capacity(rows);
        while output.len() < rows {
            let mut any_member_produced = false;
            let mut row = PhysicalRow::default();
            for child in &mut self.children {
                let member_row = Self::next_child_row(child, demanded)?;
                any_member_produced |= member_row.is_some();
                let member_row = member_row.unwrap_or_else(|| {
                    PhysicalRow::nulls(child.operator.row_schema().physical_width())
                });
                row = PhysicalRow::concat_left_owned(row, &member_row);
            }
            if !any_member_produced {
                self.exhausted = true;
                break;
            }
            if self.ordinality {
                row = row.append_values(vec![Value::Int(self.next_ordinality)]);
                self.next_ordinality = self.next_ordinality.checked_add(1).ok_or_else(|| {
                    ExecError::Other("ROWS FROM ordinality exceeded bigint range".into())
                })?;
            }
            output.push(row);
        }
        if output.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Batch::from_physical_rows(self.schema.clone(), output)))
        }
    }
}
