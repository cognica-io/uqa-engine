//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Range relationships compare admitted bounds; covers copy only their selected endpoints.

use super::construction::copy_bound;
use super::{
    CanonicalMultirange, CanonicalRange, Ordering, Produced, ProductionControl, RangeSemantics,
    RangeSubtype, Result, Value,
};

pub(in crate::expr) type CompareBound<'a> =
    dyn Fn(&Value, &Value, &ProductionControl<'_>) -> Result<Ordering> + 'a;

pub(in crate::expr) fn native_comparison(
    subtype: RangeSubtype,
) -> impl Fn(&Value, &Value, &ProductionControl<'_>) -> Result<Ordering> {
    move |a, b, control| RangeSemantics::native(subtype).compare(a, b, control)
}

impl<I: PartialEq> CanonicalRange<I> {
    /// Compare the outer endpoints of two normalized sets of ranges. An empty range or multirange has no position relative to another set.
    pub(in crate::expr) fn relative_position(
        left: &[Self],
        right: &[Self],
        operation: crate::ast::RangeFunctionOperation,
        compare: &CompareBound<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<bool> {
        use crate::ast::RangeFunctionOperation as Op;
        fn ends<I>(
            ranges: &[CanonicalRange<I>],
        ) -> Option<(&CanonicalRange<I>, &CanonicalRange<I>)> {
            let first = ranges.first().filter(|range| !range.is_empty())?;
            Some((first, ranges.last()?))
        }
        control.check()?;
        let Some(((first, last), (other_first, other_last))) = ends(left).zip(ends(right)) else {
            return Ok(false);
        };
        match operation {
            Op::StrictlyLeft => upper_before_lower(last, other_first, compare, control),
            Op::StrictlyRight => upper_before_lower(other_last, first, compare, control),
            Op::DoesNotExtendRight => Ok(!last
                .upper_bound()
                .compare(other_last.upper_bound(), control, compare)?
                .is_gt()),
            Op::DoesNotExtendLeft => Ok(!first
                .lower_bound()
                .compare(other_first.lower_bound(), control, compare)?
                .is_lt()),
            _ => unreachable!("selected range position operator"),
        }
    }

    pub(in crate::expr) fn contains_value_with_control(
        &self,
        value: &Value,
        compare: &CompareBound<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<bool> {
        control.check()?;
        if self.empty || matches!(value, Value::Null) {
            return Ok(false);
        }
        if let Some(lower) = self.lower() {
            match compare(value, lower, control)? {
                Ordering::Less => return Ok(false),
                Ordering::Equal if !self.lower_inclusive => return Ok(false),
                _ => {}
            }
        }
        Ok(match self.upper() {
            Some(upper) => match compare(value, upper, control)? {
                Ordering::Less => true,
                Ordering::Equal => self.upper_inclusive,
                Ordering::Greater => false,
            },
            None => true,
        })
    }

    pub(in crate::expr) fn overlaps_with_control(
        &self,
        other: &Self,
        compare: &CompareBound<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<bool> {
        control.check()?;
        Ok(self.subtype == other.subtype
            && !self.empty
            && !other.empty
            && !upper_before_lower(self, other, compare, control)?
            && !upper_before_lower(other, self, compare, control)?)
    }

    pub(in crate::expr) fn adjacent_with_control(
        &self,
        other: &Self,
        compare: &CompareBound<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<bool> {
        control.check()?;
        if self.subtype != other.subtype
            || self.empty
            || other.empty
            || self.overlaps_with_control(other, compare, control)?
        {
            return Ok(false);
        }
        Ok(touching(
            compare,
            self.upper(),
            self.upper_inclusive,
            other.lower(),
            other.lower_inclusive,
            control,
        )? || touching(
            compare,
            other.upper(),
            other.upper_inclusive,
            self.lower(),
            self.lower_inclusive,
            control,
        )?)
    }

    pub(in crate::expr) fn contains_range_with_control(
        &self,
        other: &Self,
        compare: &CompareBound<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<bool> {
        control.check()?;
        if self.subtype != other.subtype {
            return Ok(false);
        }
        if other.empty {
            return Ok(true);
        }
        if self.empty {
            return Ok(false);
        }
        Ok(!self
            .lower_bound()
            .compare(other.lower_bound(), control, compare)?
            .is_gt()
            && !self
                .upper_bound()
                .compare(other.upper_bound(), control, compare)?
                .is_lt())
    }
}

impl CanonicalRange {
    pub(in crate::expr) fn merge_cover_with_control(
        &self,
        other: &Self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>> {
        cover(
            [self, other],
            if self.empty {
                other.subtype
            } else {
                self.subtype
            },
            control,
        )
    }
}

impl CanonicalMultirange {
    pub(in crate::expr) fn merge_cover_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<CanonicalRange>> {
        cover(self.ranges.iter(), self.subtype, control)
    }
}

fn upper_before_lower<I>(
    left: &CanonicalRange<I>,
    right: &CanonicalRange<I>,
    compare: &CompareBound<'_>,
    control: &ProductionControl<'_>,
) -> Result<bool> {
    Ok(left
        .upper_bound()
        .compare(right.lower_bound(), control, compare)?
        .is_lt())
}

fn touching(
    compare: &CompareBound<'_>,
    upper: Option<&Value>,
    upper_inclusive: bool,
    lower: Option<&Value>,
    lower_inclusive: bool,
    control: &ProductionControl<'_>,
) -> Result<bool> {
    Ok(match (upper, lower) {
        (Some(upper), Some(lower)) => {
            compare(upper, lower, control)?.is_eq() && upper_inclusive != lower_inclusive
        }
        _ => false,
    })
}

fn cover<'a>(
    ranges: impl IntoIterator<Item = &'a CanonicalRange>,
    subtype: RangeSubtype,
    control: &ProductionControl<'_>,
) -> Result<Produced<CanonicalRange>> {
    cover_bounds(ranges, &native_comparison(subtype), control)?
        .construct_with_operations(RangeSemantics::native(subtype), control)
}

pub(in crate::expr) fn cover_bounds<'a, I: 'a>(
    ranges: impl IntoIterator<Item = &'a CanonicalRange<I>>,
    compare: &CompareBound<'_>,
    control: &ProductionControl<'_>,
) -> Result<super::RangeBoundsInput> {
    let mut bounds: Option<BorrowedCover<'_>> = None;
    for range in ranges {
        control.check()?;
        if range.empty {
            continue;
        }
        if let Some(bounds) = &mut bounds {
            bounds.include(range, compare, control)?;
        } else {
            bounds = Some(BorrowedCover {
                lower: range.lower(),
                upper: range.upper(),
                lower_inclusive: range.lower_inclusive,
                upper_inclusive: range.upper_inclusive,
            });
        }
    }
    let Some(bounds) = bounds else {
        return Ok(super::RangeBoundsInput::Empty);
    };
    Ok(super::RangeBoundsInput::Bounds {
        lower: copy_bound(bounds.lower, control)?,
        upper: copy_bound(bounds.upper, control)?,
        lower_inclusive: bounds.lower_inclusive,
        upper_inclusive: bounds.upper_inclusive,
    })
}

struct BorrowedCover<'a> {
    lower: Option<&'a Value>,
    upper: Option<&'a Value>,
    lower_inclusive: bool,
    upper_inclusive: bool,
}

impl<'a> BorrowedCover<'a> {
    fn include<I>(
        &mut self,
        range: &'a CanonicalRange<I>,
        compare: &CompareBound<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<()> {
        match (self.lower, range.lower()) {
            (None, _) => {}
            (_, None) => {
                self.lower = None;
                self.lower_inclusive = false;
            }
            (Some(left), Some(right)) => match compare(left, right, control)? {
                Ordering::Greater => {
                    self.lower = Some(right);
                    self.lower_inclusive = range.lower_inclusive;
                }
                Ordering::Equal => self.lower_inclusive |= range.lower_inclusive,
                Ordering::Less => {}
            },
        }
        match (self.upper, range.upper()) {
            (None, _) => {}
            (_, None) => {
                self.upper = None;
                self.upper_inclusive = false;
            }
            (Some(left), Some(right)) => match compare(left, right, control)? {
                Ordering::Less => {
                    self.upper = Some(right);
                    self.upper_inclusive = range.upper_inclusive;
                }
                Ordering::Equal => self.upper_inclusive |= range.upper_inclusive,
                Ordering::Greater => {}
            },
        }
        Ok(())
    }
}
