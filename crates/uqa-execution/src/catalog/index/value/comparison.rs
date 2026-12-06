//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL comparisons for keys whose operators cannot be represented by an infallible B-tree comparator.

use uqa_core::{memory::ProductionControl, Predicate, Value};
use uqa_sql::{expr::value_comparison_can_fail, SQLError};

/// A fallible key also needs evaluation for raw field probes. These requirements
/// only become stricter as keys are added; rebuilding or clearing resets them.
#[derive(Clone, Copy, Default)]
pub(super) enum StoredComparison {
    #[default]
    Ordered,
    TypedField,
    Fallible,
}

impl StoredComparison {
    pub(super) fn include(&mut self, value: &Value) {
        if value_comparison_can_fail(value) {
            *self = Self::Fallible;
        } else if !self.can_fail() && field_needs_typed_comparison(value) {
            *self = Self::TypedField;
        }
    }

    pub(super) fn can_fail(self) -> bool {
        matches!(self, Self::Fallible)
    }

    pub(super) fn field_needs_evaluation(self) -> bool {
        !matches!(self, Self::Ordered)
    }
}

/// Raw field probes are not SQL-bound: enum operands can have different types,
/// and record/anonymous-row equality crosses distinct storage key variants.
pub(super) fn field_needs_typed_comparison(value: &Value) -> bool {
    let (typed, children) = typed_children(value);
    typed || children.is_some_and(|mut children| children.any(field_needs_typed_comparison))
}

fn typed_children(value: &Value) -> (bool, Option<std::slice::Iter<'_, Value>>) {
    match value {
        Value::Enum(_) | Value::Record(_) => (true, None),
        Value::Array(array) => (false, Some(array.elements().iter())),
        Value::Row(values) => (false, Some(values.iter())),
        Value::List(values) => (false, Some(values.iter())),
        _ => (false, None),
    }
}

pub(super) async fn field_needs_typed_comparison_from(
    value: &Value,
    input: &mut uqa_core::image_io::AsyncImageInput<'_>,
) -> Result<bool, SQLError> {
    let mut stack = uqa_core::memory::BudgetedVec::new(input.memory);
    let mut next = Some(value);
    loop {
        input.checkpoint().await?;
        if let Some(value) = next.take() {
            let (typed, children) = typed_children(value);
            if typed {
                return Ok(true);
            }
            if let Some(children) = children {
                stack.push(children)?;
            }
        } else if let Some(children) = stack.last_mut() {
            next = children.next();
            if next.is_none() {
                stack.pop();
            }
        } else {
            return Ok(false);
        }
    }
}

pub(super) fn needs_sql_comparison(predicate: &Predicate, stored_can_fail: bool) -> bool {
    match predicate {
        Predicate::IsNull | Predicate::IsNotNull => false,
        Predicate::Equals(value)
        | Predicate::NotEquals(value)
        | Predicate::GreaterThan(value)
        | Predicate::GreaterThanOrEqual(value)
        | Predicate::LessThan(value)
        | Predicate::LessThanOrEqual(value) => stored_can_fail || value_comparison_can_fail(value),
        Predicate::Between { low, high } => {
            stored_can_fail || value_comparison_can_fail(low) || value_comparison_can_fail(high)
        }
        // An index holds what a range selects as one interval only when its two ends order as its keys do.
        Predicate::Range { low, high } => {
            stored_can_fail
                || value_comparison_can_fail(low.value())
                || value_comparison_can_fail(high.value())
                || !Predicate::range_orders_as_values(low, high)
        }
        Predicate::InSet(values) => {
            !values.is_empty() && (stored_can_fail || values.iter().any(value_comparison_can_fail))
        }
    }
}

pub(super) fn matches(
    value: &Value,
    predicate: &Predicate,
    catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
) -> Result<bool, SQLError> {
    // B-tree probes use the ordering support function even for equality predicates. Raw field matching uses SQL equality after declining an unsuitable accelerator.
    let compare = |other: &Value| {
        uqa_sql::expr::compare_typed_values_with_enum_catalog(
            value,
            other,
            &ProductionControl::uncontrolled(),
            catalog,
            None,
        )
    };
    matches_comparing(
        value,
        predicate,
        |other| Ok(compare(other)?.is_eq()),
        compare,
    )
}

/// A field predicate bound to the type descriptors of its query.
#[derive(Clone, Copy)]
pub struct FieldPredicate<'a> {
    pub predicate: &'a Predicate,
    pub catalog: Option<&'a dyn uqa_sql::expr::SQLValueCatalog>,
}

impl FieldPredicate<'_> {
    /// Observe retained SQL values only when the selected predicate consumes them.
    pub(crate) fn matches(self, value: Option<&Value>) -> Result<bool, SQLError> {
        let Self { predicate, catalog } = self;
        let Some(value) = value else {
            return Ok(predicate.evaluate(None));
        };
        let control = ProductionControl::uncontrolled();
        if predicate.is_null_aware() {
            if let Value::Datum(datum) = value {
                if let Some(result) = uqa_sql::expr::datums::record_null_test_with_control(
                    datum,
                    matches!(predicate, Predicate::IsNotNull),
                    catalog,
                    &control,
                )? {
                    return Ok(result);
                }
            }
        } else if needs_sql_comparison(predicate, value_comparison_can_fail(value)) {
            return matches_comparing(
                value,
                predicate,
                |other| {
                    uqa_sql::expr::equal_typed_values_with_enum_catalog(
                        value, other, &control, catalog,
                    )
                },
                |other| {
                    uqa_sql::expr::compare_typed_values_with_enum_catalog(
                        value, other, &control, catalog, None,
                    )
                },
            );
        }
        Ok(predicate.evaluate(Some(value)))
    }
}

fn matches_comparing(
    value: &Value,
    predicate: &Predicate,
    equal: impl Fn(&Value) -> Result<bool, SQLError>,
    compare: impl Fn(&Value) -> Result<std::cmp::Ordering, SQLError>,
) -> Result<bool, SQLError> {
    if matches!(value, Value::Null) {
        return Ok(matches!(predicate, Predicate::IsNull));
    }
    Ok(match predicate {
        Predicate::Equals(other) => !matches!(other, Value::Null) && equal(other)?,
        Predicate::NotEquals(other) => !matches!(other, Value::Null) && !equal(other)?,
        Predicate::GreaterThan(other) => !matches!(other, Value::Null) && compare(other)?.is_gt(),
        Predicate::GreaterThanOrEqual(other) => {
            !matches!(other, Value::Null) && !compare(other)?.is_lt()
        }
        Predicate::LessThan(other) => !matches!(other, Value::Null) && compare(other)?.is_lt(),
        Predicate::LessThanOrEqual(other) => {
            !matches!(other, Value::Null) && !compare(other)?.is_gt()
        }
        Predicate::Between { low, high } => {
            !matches!(low, Value::Null)
                && !compare(low)?.is_lt()
                && !matches!(high, Value::Null)
                && !compare(high)?.is_gt()
        }
        Predicate::Range { low, high } => {
            !matches!(low.value(), Value::Null)
                && {
                    let above = compare(low.value())?;
                    above.is_gt() || (low.is_inclusive() && above.is_eq())
                }
                && !matches!(high.value(), Value::Null)
                && {
                    let below = compare(high.value())?;
                    below.is_lt() || (high.is_inclusive() && below.is_eq())
                }
        }
        Predicate::InSet(values) => {
            for other in values {
                if !matches!(other, Value::Null) && equal(other)? {
                    return Ok(true);
                }
            }
            false
        }
        Predicate::IsNull => false,
        Predicate::IsNotNull => true,
    })
}
