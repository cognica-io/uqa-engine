//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Aggregate ordering preserves the selected SQL operators and their failures across runs.

use crate::relational::SortKeyType;
use std::cmp::Ordering;
use uqa_core::{memory::ProductionControl, Value};
use uqa_sql::expr::enums::{EnumComparisonState, EnumLabelCatalog};
use uqa_sql::SQLError;

pub fn compare_extrema(left: &Value, right: &Value) -> Result<Ordering, SQLError> {
    ExtremaComparison::default().compare(left, right, None)
}

#[derive(Clone, Default)]
pub(super) struct ExtremaComparison(Option<std::sync::Arc<ExtremaCall>>);

struct ExtremaCall {
    collation: u32,
    state: Option<EnumComparisonState>,
    resources: uqa_core::memory::OwnedProductionControl,
}

impl ExtremaComparison {
    pub(super) fn bound(
        name: &str,
        mut ty: Option<&uqa_sql::ColumnType>,
        collation: u32,
        control: &ProductionControl<'_>,
    ) -> Self {
        let name = uqa_sql::semantics::builtin_aggregate_dispatch_name(name);
        if !name.eq_ignore_ascii_case("min") && !name.eq_ignore_ascii_case("max") {
            return Self::default();
        }
        while let Some(uqa_sql::ColumnType::Domain { base, .. }) = ty {
            ty = Some(base);
        }
        Self(Some(std::sync::Arc::new(ExtremaCall {
            collation,
            state: matches!(ty, Some(uqa_sql::ColumnType::Enum(_)))
                .then(EnumComparisonState::default),
            resources: control.capture(),
        })))
    }

    pub(super) fn compare(
        &self,
        left: &Value,
        right: &Value,
        catalog: Option<&dyn EnumLabelCatalog>,
    ) -> Result<Ordering, SQLError> {
        let call = self.0.as_deref();
        let control = call.map_or_else(ProductionControl::uncontrolled, |call| {
            call.resources.control()
        });
        control.check()?;
        // PostgreSQL MIN/MAX select array_smaller/array_larger for catalog vectors, independently of oidvector's scalar operators.
        if let (Value::LegacyVector(left), Value::LegacyVector(right)) = (left, right) {
            return Ok(left.compare_as_array(right));
        }
        uqa_sql::expr::compare_selected_values_with_catalog_and_collation(
            left,
            right,
            None,
            call.map_or(
                uqa_sql::catalog::collations::DEFAULT_COLLATION_OID as u32,
                |call| call.collation,
            ),
            &control,
            catalog,
            call.and_then(|call| call.state.as_ref()),
        )
    }
}

pub(super) struct AggregateOrderKeys {
    pub(super) types: Vec<SortKeyType>,
    pub(super) resources: uqa_core::memory::OwnedProductionControl,
}

impl AggregateOrderKeys {
    pub(super) fn parts(keys: Option<&Self>) -> (&[SortKeyType], ProductionControl<'_>) {
        keys.map_or_else(
            || (&[][..], ProductionControl::uncontrolled()),
            |keys| (&keys.types, keys.resources.control()),
        )
    }
}

/// One evaluated aggregate `ORDER BY` key with its direction and NULL placement.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AggregateSortKey {
    pub(super) value: Value,
    pub(super) descending: bool,
    pub(super) nulls_first: bool,
}

impl AggregateSortKey {
    /// A key of an aggregate's `ORDER BY` item; NULLs come first by default only when descending.
    pub(super) fn ordered(value: Value, order: &uqa_sql::ScalarOrder) -> Self {
        Self {
            value,
            descending: order.descending,
            nulls_first: order.nulls.map_or(order.descending, |nulls| {
                nulls == uqa_sql::ast::NullsOrder::First
            }),
        }
    }

    /// The default ascending key, with NULLs last.
    pub(super) fn ascending(value: Value) -> Self {
        Self::directed(value, false)
    }

    /// A key with `PostgreSQL`'s default NULL placement for its direction.
    pub(super) fn directed(value: Value, descending: bool) -> Self {
        Self {
            value,
            descending,
            nulls_first: descending,
        }
    }
}

pub(super) fn compare_sort_keys(
    left: &[AggregateSortKey],
    right: &[AggregateSortKey],
) -> Result<Ordering, SQLError> {
    compare_sort_keys_with_catalog(left, right, None, &[], None)
}

pub(super) fn compare_sort_keys_with_catalog(
    left: &[AggregateSortKey],
    right: &[AggregateSortKey],
    enums: Option<&dyn EnumLabelCatalog>,
    states: &[EnumComparisonState],
    keys: Option<&AggregateOrderKeys>,
) -> Result<Ordering, SQLError> {
    let (types, control) = AggregateOrderKeys::parts(keys);
    control.check()?;
    for (index, (left, right)) in left.iter().zip(right).enumerate() {
        let ordering = match (
            matches!(left.value, Value::Null),
            matches!(right.value, Value::Null),
        ) {
            (true, true) => Ordering::Equal,
            (true, false) if left.nulls_first => Ordering::Less,
            (true, false) => Ordering::Greater,
            (false, true) if left.nulls_first => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                let default = SortKeyType::default();
                let key = types.get(index).unwrap_or(&default);
                let ordering = key.compare(
                    &left.value,
                    &right.value,
                    &control,
                    enums,
                    states.get(index),
                )?;
                if left.descending {
                    ordering.reverse()
                } else {
                    ordering
                }
            }
        };
        if !ordering.is_eq() {
            return Ok(ordering);
        }
    }
    Ok(Ordering::Equal)
}

pub(super) fn sort_records<T>(
    rows: &mut [T],
    compare: impl Fn(&T, &T) -> Result<Ordering, SQLError>,
) -> Result<(), SQLError> {
    uqa_core::ordering::sort_by_with_control(rows, &mut || Ok(()), |left, right, _| {
        compare(left, right)
    })
}
