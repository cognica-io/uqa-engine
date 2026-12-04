//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! External sort wrapper and SQL key comparison.

use super::{
    Batch, DefaultExpressionEvaluator, ExecResult, PhysicalOperator, SQLParam, ScalarExpr,
    SharedExpressionEvaluator, Value,
};

mod keys;
pub(crate) use keys::{PreparedSortKeys, SortKeyRef, SortKeyType, SortKeyTypes, SortTerm};

#[derive(Debug, Clone)]
pub struct SortKey {
    pub expr: ScalarExpr,
    pub descending: bool,
    /// `Some(true)` forces NULLS FIRST, `Some(false)` forces NULLS
    /// LAST. `None` falls back to the SQL-standard default - NULLS
    /// LAST for ASC and NULLS FIRST for DESC.
    pub nulls_first: Option<bool>,
}

/// Byte-bounded blocking sort backed by the external merge-sort implementation.
/// Compatibility constructors use a 64 MiB budget; engine callers should pass
/// the active session's `work_mem` through [`Self::with_evaluator_and_work_mem`].
const DEFAULT_SORT_WORK_MEM_BYTES: usize = 64 * 1024 * 1024;

pub struct Sort<'a> {
    inner: crate::external_sort::ExternalSort<'a>,
}

impl Sort<'static> {
    pub fn with_work_mem(
        child: Box<dyn PhysicalOperator>,
        keys: Vec<SortKey>,
        params: Vec<SQLParam>,
        work_mem_bytes: usize,
    ) -> Self {
        Self::with_evaluator_and_work_mem(
            child,
            keys,
            DefaultExpressionEvaluator::shared(params),
            work_mem_bytes,
        )
    }

    pub fn new(
        child: Box<dyn PhysicalOperator>,
        keys: Vec<SortKey>,
        params: Vec<SQLParam>,
    ) -> Self {
        Self::with_evaluator(child, keys, DefaultExpressionEvaluator::shared(params))
    }

    /// Top-K variant: retain only the first `keep` rows of the sorted
    /// order. Uses a partial selection, so the cost is `O(n + k log k)`
    /// instead of `O(n log n)`.
    pub fn with_keep(
        child: Box<dyn PhysicalOperator>,
        keys: Vec<SortKey>,
        params: Vec<SQLParam>,
        keep: usize,
    ) -> Self {
        Self::with_evaluator_and_keep(
            child,
            keys,
            DefaultExpressionEvaluator::shared(params),
            keep,
        )
    }
}

impl<'a> Sort<'a> {
    pub fn with_evaluator(
        child: Box<dyn PhysicalOperator + 'a>,
        keys: Vec<SortKey>,
        evaluator: SharedExpressionEvaluator<'a>,
    ) -> Self {
        Self::with_evaluator_and_work_mem(child, keys, evaluator, DEFAULT_SORT_WORK_MEM_BYTES)
    }

    pub fn with_evaluator_and_work_mem(
        child: Box<dyn PhysicalOperator + 'a>,
        keys: Vec<SortKey>,
        evaluator: SharedExpressionEvaluator<'a>,
        work_mem_bytes: usize,
    ) -> Self {
        Self {
            inner: crate::external_sort::ExternalSort::new(
                child,
                keys,
                evaluator,
                None,
                work_mem_bytes,
            ),
        }
    }

    pub fn with_evaluator_and_keep(
        child: Box<dyn PhysicalOperator + 'a>,
        keys: Vec<SortKey>,
        evaluator: SharedExpressionEvaluator<'a>,
        keep: usize,
    ) -> Self {
        Self {
            inner: crate::external_sort::ExternalSort::new(
                child,
                keys,
                evaluator,
                Some(keep),
                DEFAULT_SORT_WORK_MEM_BYTES,
            ),
        }
    }
}

/// Compare two pre-computed sort-key vectors under `keys` semantics:
/// per-key direction plus `PostgreSQL` NULLS placement (default NULLS
/// LAST for ascending, NULLS FIRST for descending).
pub fn compare_sort_key_values(
    keys: &[SortKey],
    av: &[Value],
    bv: &[Value],
) -> ExecResult<std::cmp::Ordering> {
    compare_sort_key_values_by(keys, |index| (&av[index], &bv[index]))
}

pub(crate) fn compare_sort_key_values_by<'a>(
    keys: &[SortKey],
    values: impl FnMut(usize) -> (&'a Value, &'a Value),
) -> ExecResult<std::cmp::Ordering> {
    SortComparison {
        keys,
        types: &[],
        control: uqa_core::memory::ProductionControl::uncontrolled(),
        enums: None,
        states: &[],
        domain: SortComparisonDomain::SQLOrdering,
        cancellation: None,
    }
    .compare_by(values)
}

/// One ordering support call per key, retained across run generation, top-K selection and merge passes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SortComparisonDomain {
    SQLOrdering,
    Grouping,
    Physical,
}

#[derive(Clone, Copy)]
pub(crate) struct SortComparison<'a> {
    pub(crate) keys: &'a [SortKey],
    pub(crate) types: &'a [SortKeyType],
    pub(crate) control: uqa_core::memory::ProductionControl<'a>,
    pub(crate) enums: Option<&'a dyn uqa_sql::expr::enums::EnumLabelCatalog>,
    pub(crate) states: &'a [uqa_sql::expr::enums::EnumComparisonState],
    pub(crate) domain: SortComparisonDomain,
    pub(crate) cancellation: Option<&'a uqa_core::CancellationToken>,
}

impl SortComparison<'_> {
    pub(crate) fn compare_by<'v>(
        &self,
        mut values: impl FnMut(usize) -> (&'v Value, &'v Value),
    ) -> ExecResult<std::cmp::Ordering> {
        use std::cmp::Ordering;
        if let Some(cancellation) = self.cancellation {
            cancellation.check().map_err(uqa_sql::SQLError::Cancelled)?;
        }
        for (i, k) in self.keys.iter().enumerate() {
            let (a, b) = values(i);
            if self.domain == SortComparisonDomain::Physical {
                let order = a.cmp(b);
                if !order.is_eq() {
                    return Ok(order);
                }
                continue;
            }
            let a_null = matches!(a, Value::Null);
            let b_null = matches!(b, Value::Null);
            let nulls_first = k.nulls_first.unwrap_or(k.descending);
            if a_null || b_null {
                let null_cmp = if a_null == b_null {
                    Ordering::Equal
                } else if a_null {
                    if nulls_first {
                        Ordering::Less
                    } else {
                        Ordering::Greater
                    }
                } else if nulls_first {
                    Ordering::Greater
                } else {
                    Ordering::Less
                };
                if null_cmp != Ordering::Equal {
                    return Ok(null_cmp);
                }
                continue;
            }
            let default = SortKeyType::default();
            let key = self.types.get(i).unwrap_or(&default);
            let ord = if self.domain == SortComparisonDomain::Grouping {
                uqa_sql::expr::compare_selected_grouping_values_with_catalog_and_collation(
                    a,
                    b,
                    key.ty.as_ref(),
                    key.collation,
                    &self.control,
                    self.enums,
                )?
            } else {
                key.compare(a, b, &self.control, self.enums, self.states.get(i))?
            };
            let ord = if k.descending { ord.reverse() } else { ord };
            if ord != Ordering::Equal {
                return Ok(ord);
            }
        }
        Ok(Ordering::Equal)
    }
}

/// DISTINCT and WITH TIES use equality, without invoking a scalar ordering support function.
pub(crate) fn equal_typed_sort_key_values(
    left: &[Value],
    right: &[Value],
    types: &[Option<uqa_sql::ColumnType>],
    enums: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
) -> ExecResult<bool> {
    equal_sort_keys_by(left, right, |i, left, right| {
        uqa_sql::expr::equal_selected_values_with_catalog(
            left,
            right,
            types.get(i).and_then(Option::as_ref),
            &uqa_core::memory::ProductionControl::uncontrolled(),
            enums,
        )
    })
}

pub(crate) fn equal_bound_sort_key_values(
    left: &[Value],
    right: &[Value],
    types: &[SortKeyType],
    control: &uqa_core::memory::ProductionControl<'_>,
    catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
) -> ExecResult<bool> {
    let default = SortKeyType::default();
    equal_sort_keys_by(left, right, |i, left, right| {
        types
            .get(i)
            .unwrap_or(&default)
            .equal(left, right, control, catalog)
    })
}

fn equal_sort_keys_by(
    left: &[Value],
    right: &[Value],
    mut equal: impl FnMut(usize, &Value, &Value) -> Result<bool, uqa_sql::SQLError>,
) -> ExecResult<bool> {
    if left.len() != right.len() {
        return Ok(false);
    }
    for (index, (left, right)) in left.iter().zip(right).enumerate() {
        if !equal(index, left, right)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn compare_values(
    a: &Value,
    b: &Value,
) -> Result<std::cmp::Ordering, uqa_sql::SQLError> {
    use std::cmp::Ordering::*;
    Ok(match (a, b) {
        (Value::Null, Value::Null) => Equal,
        (Value::Null, _) => Less,
        (_, Value::Null) => Greater,
        (Value::Temporal(x), Value::Str(y)) => x
            .parse_same_kind(y)
            .map_or_else(|| a.cmp(b), |parsed| x.cmp(&parsed)),
        (Value::Str(x), Value::Temporal(y)) => y
            .parse_same_kind(x)
            .map_or_else(|| a.cmp(b), |parsed| parsed.cmp(y)),
        _ => crate::aggregation::compare_extrema(a, b)?,
    })
}

impl PhysicalOperator for Sort<'_> {
    fn row_schema(&self) -> &super::RowSchema {
        self.inner.row_schema()
    }

    fn supports_batched_consumption(&self) -> bool {
        self.inner.supports_batched_consumption()
    }

    fn output_ordering(&self) -> &[crate::PhysicalOrder] {
        self.inner.output_ordering()
    }

    fn backward_scan_support(&self) -> crate::BackwardScanSupport {
        crate::BackwardScanSupport::Materialize
    }

    fn open(&mut self) -> ExecResult<()> {
        self.inner.open()
    }

    fn next(&mut self) -> ExecResult<Option<Batch>> {
        self.inner.next()
    }

    fn close(&mut self) -> ExecResult<()> {
        self.inner.close()
    }
}

// -------------------------------------------------------------------------
// Limit / Offset
// -------------------------------------------------------------------------
