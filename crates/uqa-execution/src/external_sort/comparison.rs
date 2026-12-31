//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The same SQL key support state follows rows through every external sort run.

use super::{
    DecoratedRow, ExecError, ExecResult, ExternalSort, Ordering, PhysicalOperator, PhysicalRow,
    RowSchema, SortComparison, SortComparisonDomain, SortKey, Value,
};

/// The child proves ordering on a leading set of bound columns. Preserve
/// one lookahead row between groups and evaluate suffix expressions only
/// in groups that the consumer actually requests.
pub(super) struct PrefixGroups {
    pub(super) remaining: Option<usize>,
    width: usize,
    pending: crate::physical::demand::PendingRows,
    lookahead: Option<PhysicalRow>,
    boundary: bool,
    _memory: Option<uqa_core::memory::MemoryReservation>,
}

impl PrefixGroups {
    pub(super) fn clear(&mut self) {
        self.pending.clear();
        self.lookahead = None;
        self.boundary = false;
    }

    pub(super) fn advance(&mut self) -> bool {
        self.boundary = false;
        self.lookahead.is_some()
    }
}

/// Only a proven prefix in the SQL comparison domain can split a sort.
pub(crate) struct SortInput {
    pub(super) domain: SortComparisonDomain,
    prefix: usize,
}

impl From<SortComparisonDomain> for SortInput {
    fn from(domain: SortComparisonDomain) -> Self {
        Self { domain, prefix: 0 }
    }
}

impl SortInput {
    pub(crate) fn required(
        input: &dyn PhysicalOperator,
        keys: &[crate::relational::SortKeyRef<'_>],
    ) -> Option<Self> {
        let prefix = input
            .output_ordering()
            .iter()
            .zip(keys)
            .take_while(|(actual, key)| {
                key.physical_order(input.row_schema())
                    .is_some_and(|required| actual.satisfies(&required))
            })
            .count();
        (prefix != keys.len()).then_some(Self {
            domain: SortComparisonDomain::SQLOrdering,
            prefix,
        })
    }

    pub(super) fn groups(
        self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<Box<PrefixGroups>>, uqa_sql::SQLError> {
        if self.prefix == 0 {
            return Ok(None);
        }
        Ok(Some(Box::new(PrefixGroups {
            width: self.prefix,
            remaining: None,
            pending: crate::physical::demand::PendingRows::default(),
            lookahead: None,
            boundary: false,
            _memory: control.reserve(size_of::<PrefixGroups>())?,
        })))
    }
}

impl ExternalSort<'_> {
    pub(super) fn next_input(
        &mut self,
        whole: &mut crate::physical::demand::PendingRows,
    ) -> ExecResult<Option<PhysicalRow>> {
        let Some(groups) = &mut self.groups else {
            return whole.next_row(self.child.as_mut(), false);
        };
        if groups.boundary {
            return Ok(None);
        }
        let row = match groups.lookahead.take() {
            Some(row) => row,
            None => match groups.pending.next_row(self.child.as_mut(), true)? {
                Some(row) => row,
                None => return Ok(None),
            },
        };
        let Some(next) = groups.pending.next_row(self.child.as_mut(), true)? else {
            groups.boundary = true;
            return Ok(Some(row));
        };
        let width = groups.width;
        let mut prefix = self.comparison();
        prefix.keys = &prefix.keys[..width];
        let ordering = self.child.output_ordering();
        let schema = self.child.row_schema();
        let same = prefix
            .compare_by(|index| {
                let slot = schema.physical_slot(ordering[index].position);
                (
                    slot.and_then(|i| row.value(i)).unwrap_or(&Value::Null),
                    slot.and_then(|i| next.value(i)).unwrap_or(&Value::Null),
                )
            })?
            .is_eq();
        let groups = self.groups.as_mut().expect("active prefix group");
        groups.boundary = !same;
        groups.lookahead = Some(next);
        Ok(Some(row))
    }
}

pub(super) fn compare_records(
    keys: &SortComparison<'_>,
    source_width: usize,
    left: &DecoratedRow,
    right: &DecoratedRow,
) -> ExecResult<Ordering> {
    Ok(keys
        .compare_by(|index| {
            (
                left.row
                    .value(source_width + index)
                    .expect("validated external sort run key"),
                right
                    .row
                    .value(source_width + index)
                    .expect("validated external sort run key"),
            )
        })?
        .then_with(|| left.sequence.cmp(&right.sequence)))
}

impl ExternalSort<'_> {
    pub(super) fn comparison(&self) -> SortComparison<'_> {
        SortComparison {
            keys: &self.keys,
            types: self.key_types.as_slice(),
            control: self.key_types.control(),
            enums: self.evaluator.enum_labels(),
            states: &self.comparison_states,
            domain: self.comparison_domain,
            cancellation: self.cancellation.as_ref(),
        }
    }
}

impl<'a> ExternalSort<'a> {
    /// Internal stored-key construction uses Core ordering, including NULL and representation identities. This path performs no SQL binding, evaluation or operator lookup and advertises no SQL ordering.
    pub(crate) fn physical_columns(
        child: Box<dyn PhysicalOperator + 'a>,
        positions: Vec<usize>,
        work_mem_bytes: usize,
        cancellation: &uqa_core::CancellationToken,
    ) -> ExecResult<Self> {
        if positions
            .iter()
            .any(|&position| position >= child.row_schema().physical_width())
        {
            return Err(ExecError::Other("physical sort key outside row".into()));
        }
        let keys = positions
            .iter()
            .map(|_| SortKey {
                expr: uqa_sql::ir::ScalarExpr::Literal(Value::Null),
                descending: false,
                nulls_first: Some(true),
            })
            .collect();
        let mut sort = Self::new(
            child,
            keys,
            crate::relational::DefaultExpressionEvaluator::shared(Vec::new()),
            None,
            work_mem_bytes,
        );
        sort.comparison_domain = SortComparisonDomain::Physical;
        sort.physical_key_slots = positions;
        sort.cancellation = Some(cancellation.clone());
        sort.ordering.clear();
        Ok(sort)
    }

    pub(super) fn capture_keys(
        &self,
        schema: &RowSchema,
        row: &PhysicalRow,
    ) -> ExecResult<Vec<Value>> {
        if let Some(cancellation) = &self.cancellation {
            cancellation.check().map_err(uqa_sql::SQLError::Cancelled)?;
        }
        if self.comparison_domain == SortComparisonDomain::Physical {
            return self
                .physical_key_slots
                .iter()
                .map(|&slot| {
                    row.value(slot)
                        .cloned()
                        .ok_or_else(|| ExecError::Other("physical sort key outside row".into()))
                })
                .collect();
        }
        self.keys
            .iter()
            .map(|key| {
                self.evaluator.evaluate_physical_with_function_states(
                    &key.expr,
                    schema,
                    row,
                    self.keys.calls(),
                )
            })
            .collect()
    }
}
