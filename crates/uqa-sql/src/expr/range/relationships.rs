//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Range relationships compare admitted numeric bounds; covers copy only their selected endpoints.

use super::construction::copy_bound;
use super::{
    CanonicalMultirange, CanonicalRange, Ordering, Produced, ProductionControl, RangeSemantics,
    RangeSubtype, Result, Value,
};

impl CanonicalRange {
    /// Compare the outer endpoints of two normalized sets of ranges. An empty range or multirange has no position relative to another set.
    pub(in crate::expr) fn relative_position(
        left: &[Self],
        right: &[Self],
        operation: crate::ast::RangeFunctionOperation,
        control: &ProductionControl<'_>,
    ) -> Result<bool> {
        use crate::ast::RangeFunctionOperation as Op;
        fn ends(ranges: &[CanonicalRange]) -> Option<(&CanonicalRange, &CanonicalRange)> {
            let first = ranges.first().filter(|range| !range.is_empty())?;
            Some((first, ranges.last()?))
        }
        control.check()?;
        let Some(((first, last), (other_first, other_last))) = ends(left).zip(ends(right)) else {
            return Ok(false);
        };
        let compare = |a: &Value, b: &Value, control: &ProductionControl<'_>| {
            first.semantics().compare(a, b, control)
        };
        match operation {
            Op::StrictlyLeft => upper_before_lower(last, other_first, control),
            Op::StrictlyRight => upper_before_lower(other_last, first, control),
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
        control: &ProductionControl<'_>,
    ) -> Result<bool> {
        control.check()?;
        if self.empty || matches!(value, Value::Null) {
            return Ok(false);
        }
        if let Some(lower) = self.lower() {
            match self.semantics().compare(value, lower, control)? {
                Ordering::Less => return Ok(false),
                Ordering::Equal if !self.lower_inclusive => return Ok(false),
                _ => {}
            }
        }
        Ok(match self.upper() {
            Some(upper) => match self.semantics().compare(value, upper, control)? {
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
        control: &ProductionControl<'_>,
    ) -> Result<bool> {
        control.check()?;
        Ok(self.subtype == other.subtype
            && !self.empty
            && !other.empty
            && !upper_before_lower(self, other, control)?
            && !upper_before_lower(other, self, control)?)
    }

    pub(in crate::expr) fn adjacent_with_control(
        &self,
        other: &Self,
        control: &ProductionControl<'_>,
    ) -> Result<bool> {
        control.check()?;
        if self.subtype != other.subtype
            || self.empty
            || other.empty
            || self.overlaps_with_control(other, control)?
        {
            return Ok(false);
        }
        let semantics = self.semantics();
        Ok(touching(
            semantics,
            self.upper(),
            self.upper_inclusive,
            other.lower(),
            other.lower_inclusive,
            control,
        )? || touching(
            semantics,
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
        let compare = |a: &Value, b: &Value, control: &ProductionControl<'_>| {
            self.semantics().compare(a, b, control)
        };
        Ok(!self
            .lower_bound()
            .compare(other.lower_bound(), control, compare)?
            .is_gt()
            && !self
                .upper_bound()
                .compare(other.upper_bound(), control, compare)?
                .is_lt())
    }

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

fn upper_before_lower(
    left: &CanonicalRange,
    right: &CanonicalRange,
    control: &ProductionControl<'_>,
) -> Result<bool> {
    Ok(left
        .upper_bound()
        .compare(right.lower_bound(), control, |a, b, control| {
            left.semantics().compare(a, b, control)
        })?
        .is_lt())
}

fn touching(
    semantics: &RangeSemantics,
    upper: Option<&Value>,
    upper_inclusive: bool,
    lower: Option<&Value>,
    lower_inclusive: bool,
    control: &ProductionControl<'_>,
) -> Result<bool> {
    Ok(match (upper, lower) {
        (Some(upper), Some(lower)) => {
            semantics.compare(upper, lower, control)?.is_eq() && upper_inclusive != lower_inclusive
        }
        _ => false,
    })
}

fn cover<'a>(
    ranges: impl IntoIterator<Item = &'a CanonicalRange>,
    subtype: RangeSubtype,
    control: &ProductionControl<'_>,
) -> Result<Produced<CanonicalRange>> {
    let mut bounds: Option<BorrowedCover<'_>> = None;
    for range in ranges {
        control.check()?;
        if range.empty {
            continue;
        }
        if let Some(bounds) = &mut bounds {
            bounds.include(range, control)?;
        } else {
            bounds = Some(BorrowedCover {
                subtype: range.subtype,
                lower: range.lower(),
                upper: range.upper(),
                lower_inclusive: range.lower_inclusive,
                upper_inclusive: range.upper_inclusive,
            });
        }
    }
    let Some(bounds) = bounds else {
        return Ok(control.finish(CanonicalRange::empty(subtype), control.empty_reservation())?);
    };
    let lower = copy_bound(bounds.lower, control)?;
    let upper = copy_bound(bounds.upper, control)?;
    let (lower, lower_memory) = lower.into_parts();
    let (upper, upper_memory) = upper.into_parts();
    Ok(control.finish(
        CanonicalRange {
            subtype: bounds.subtype,
            lower,
            upper,
            lower_inclusive: bounds.lower_inclusive,
            upper_inclusive: bounds.upper_inclusive,
            empty: false,
        },
        control.combine(lower_memory, upper_memory),
    )?)
}

struct BorrowedCover<'a> {
    subtype: RangeSubtype,
    lower: Option<&'a Value>,
    upper: Option<&'a Value>,
    lower_inclusive: bool,
    upper_inclusive: bool,
}

impl<'a> BorrowedCover<'a> {
    fn include(
        &mut self,
        range: &'a CanonicalRange,
        control: &ProductionControl<'_>,
    ) -> Result<()> {
        let semantics = RangeSemantics::native(self.subtype);
        match (self.lower, range.lower()) {
            (None, _) => {}
            (_, None) => {
                self.lower = None;
                self.lower_inclusive = false;
            }
            (Some(left), Some(right)) => match semantics.compare(left, right, control)? {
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
            (Some(left), Some(right)) => match semantics.compare(left, right, control)? {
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
