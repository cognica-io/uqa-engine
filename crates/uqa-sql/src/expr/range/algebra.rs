//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Range set operators use the selected endpoint comparison and canonical function.

use super::comparison::Bound;
use super::construction::{copy_bound, joins};
use super::{
    multirange_from_ranges_with_operations, range_from_bounds_with_operations, CanonicalMultirange,
    CanonicalRange, Produced, ProductionControl, RangeConstruction, Result, SQLError,
};
use crate::ast::BinaryOp;
use std::cmp::Ordering;
use std::iter::Peekable;
use std::slice::Iter;
use uqa_core::memory::ProductionVec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeArithmetic {
    Union,
    Difference,
    Intersection,
}

impl RangeArithmetic {
    pub(crate) const fn for_operator(op: BinaryOp) -> Option<Self> {
        match op {
            BinaryOp::Add => Some(Self::Union),
            BinaryOp::Subtract => Some(Self::Difference),
            BinaryOp::Multiply => Some(Self::Intersection),
            _ => None,
        }
    }
}

pub(super) enum EmptyMultirangeResult {
    Left,
    Right,
    EmptyLeftType,
}

impl RangeArithmetic {
    pub(super) fn empty_multirange_result(
        self,
        left_empty: bool,
        right_empty: bool,
    ) -> Option<EmptyMultirangeResult> {
        use EmptyMultirangeResult::{EmptyLeftType, Left, Right};
        match (self, left_empty, right_empty) {
            (Self::Union, true, _) => Some(Right),
            (Self::Intersection, false, true) => Some(EmptyLeftType),
            (_, true, _) | (_, _, true) => Some(Left),
            _ => None,
        }
    }
}

pub(super) fn mismatched_types(multirange: bool) -> SQLError {
    SQLError::Routine {
        sqlstate: "XX000".into(),
        message: if multirange {
            "multirange types do not match"
        } else {
            "range types do not match"
        }
        .into(),
    }
}

#[derive(Clone, Copy)]
struct Span<'a> {
    lower: Bound<'a>,
    upper: Bound<'a>,
}

impl<'a> Span<'a> {
    fn of<I>(range: &'a CanonicalRange<I>) -> Self {
        Self {
            lower: range.lower_bound(),
            upper: range.upper_bound(),
        }
    }

    fn build<O: RangeConstruction + ?Sized>(
        self,
        ops: &O,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<CanonicalRange<O::Identity>>> {
        range_from_bounds_with_operations(
            copy_bound(self.lower.value, control)?,
            copy_bound(self.upper.value, control)?,
            self.lower.inclusive,
            self.upper.inclusive,
            ops,
            control,
        )
    }

    fn intersection<O: RangeConstruction + ?Sized>(
        self,
        other: Self,
        ops: &O,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>> {
        let lower = if order(self.lower, other.lower, ops, control)?.is_lt() {
            other.lower
        } else {
            self.lower
        };
        let upper = if order(self.upper, other.upper, ops, control)?.is_gt() {
            other.upper
        } else {
            self.upper
        };
        Ok((!order(lower, upper, ops, control)?.is_gt()).then_some(Self { lower, upper }))
    }

    fn subtract<O: RangeConstruction + ?Sized>(
        self,
        other: Self,
        ops: &O,
        control: &ProductionControl<'_>,
    ) -> Result<Difference<'a>> {
        if order(self.upper, other.lower, ops, control)?.is_lt() {
            return Ok(Difference::Before);
        }
        if order(other.upper, self.lower, ops, control)?.is_lt() {
            return Ok(Difference::After);
        }
        let head = order(self.lower, other.lower, ops, control)?
            .is_lt()
            .then_some(Self {
                lower: self.lower,
                upper: other.lower.complement(),
            });
        let tail = order(self.upper, other.upper, ops, control)?
            .is_gt()
            .then_some(Self {
                lower: other.upper.complement(),
                upper: self.upper,
            });
        Ok(Difference::Overlapping { head, tail })
    }
}

enum Difference<'a> {
    Before,
    After,
    Overlapping {
        head: Option<Span<'a>>,
        tail: Option<Span<'a>>,
    },
}

// A canonical function can leave an observable empty member. It contributes no endpoints to set arithmetic.
fn peek_nonempty<'a, I>(
    members: &mut Peekable<Iter<'a, CanonicalRange<I>>>,
    control: &ProductionControl<'_>,
) -> Result<Option<&'a CanonicalRange<I>>> {
    while members.next_if(|member| member.is_empty()).is_some() {
        control.check()?;
    }
    Ok(members.peek().copied())
}

fn order<O: RangeConstruction + ?Sized>(
    a: Bound<'_>,
    b: Bound<'_>,
    ops: &O,
    control: &ProductionControl<'_>,
) -> Result<Ordering> {
    a.compare(b, control, |left, right, control| {
        ops.compare_bounds(left, right, control)
    })
}

fn copy_range<I: Copy>(
    range: &CanonicalRange<I>,
    control: &ProductionControl<'_>,
) -> Result<Produced<CanonicalRange<I>>> {
    let (lower, lower_memory) = copy_bound(range.lower(), control)?.into_parts();
    let (upper, upper_memory) = copy_bound(range.upper(), control)?.into_parts();
    Ok(control.finish(
        CanonicalRange {
            subtype: range.subtype,
            lower,
            upper,
            lower_inclusive: range.lower_inclusive,
            upper_inclusive: range.upper_inclusive,
            empty: range.empty,
        },
        control.combine(lower_memory, upper_memory),
    )?)
}

fn disconnected(operation: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "22000".into(),
        message: format!("result of range {operation} would not be contiguous"),
    }
}

pub fn range_arithmetic_with_operations<O: RangeConstruction + ?Sized>(
    op: RangeArithmetic,
    left: Produced<CanonicalRange<O::Identity>>,
    right: Produced<CanonicalRange<O::Identity>>,
    ops: &O,
    control: &ProductionControl<'_>,
) -> Result<Produced<CanonicalRange<O::Identity>>> {
    control.check()?;
    if left.subtype != ops.identity() || right.subtype != ops.identity() {
        return Err(mismatched_types(false));
    }
    if left.empty || right.empty {
        return Ok(match op {
            RangeArithmetic::Union if left.empty => right,
            RangeArithmetic::Intersection if !left.empty => right,
            _ => left,
        });
    }
    let (a, b) = (Span::of(&left), Span::of(&right));
    let result = match op {
        RangeArithmetic::Intersection => a.intersection(b, ops, control)?,
        RangeArithmetic::Difference => match a.subtract(b, ops, control)? {
            Difference::Before | Difference::After => return Ok(left),
            Difference::Overlapping {
                head: Some(_),
                tail: Some(_),
            } => return Err(disconnected("difference")),
            Difference::Overlapping { head, tail } => head.or(tail),
        },
        RangeArithmetic::Union => {
            let lower = order(a.lower, b.lower, ops, control)?;
            let (first, second) = if lower.is_gt() {
                (&*right, &*left)
            } else {
                (&*left, &*right)
            };
            if !joins(first, second, ops, control)? {
                return Err(disconnected("union"));
            }
            Some(Span {
                lower: if lower.is_lt() { a.lower } else { b.lower },
                upper: if order(a.upper, b.upper, ops, control)?.is_gt() {
                    a.upper
                } else {
                    b.upper
                },
            })
        }
    };
    match result {
        Some(span) => span.build(ops, control),
        None => Ok(control.finish(
            CanonicalRange::empty(ops.identity()),
            control.empty_reservation(),
        )?),
    }
}

pub fn multirange_arithmetic_with_operations<O: RangeConstruction + ?Sized>(
    op: RangeArithmetic,
    left: Produced<CanonicalMultirange<O::Identity>>,
    right: Produced<CanonicalMultirange<O::Identity>>,
    ops: &O,
    control: &ProductionControl<'_>,
) -> Result<Produced<CanonicalMultirange<O::Identity>>> {
    control.check()?;
    if left.subtype != ops.identity() || right.subtype != ops.identity() {
        return Err(mismatched_types(true));
    }
    if let Some(result) = op.empty_multirange_result(left.is_empty(), right.is_empty()) {
        return Ok(match result {
            EmptyMultirangeResult::Left => left,
            EmptyMultirangeResult::Right | EmptyMultirangeResult::EmptyLeftType => right,
        });
    }
    let mut output = ProductionVec::new(*control);
    match op {
        RangeArithmetic::Union => {
            for range in left.ranges().iter().chain(right.ranges()) {
                output.push_produced(copy_range(range, control)?)?;
            }
        }
        RangeArithmetic::Intersection => {
            let mut left = left.ranges().iter().peekable();
            let mut right = right.ranges().iter().peekable();
            while let (Some(a), Some(b)) = (
                peek_nonempty(&mut left, control)?,
                peek_nonempty(&mut right, control)?,
            ) {
                let (a, b) = (Span::of(a), Span::of(b));
                if let Some(span) = a.intersection(b, ops, control)? {
                    output.push_produced(span.build(ops, control)?)?;
                }
                let end = order(a.upper, b.upper, ops, control)?;
                if !end.is_gt() {
                    left.next();
                }
                if !end.is_lt() {
                    right.next();
                }
            }
        }
        RangeArithmetic::Difference => {
            subtract_members(left.ranges(), right.ranges(), &mut output, ops, control)?;
        }
    }
    multirange_from_ranges_with_operations(output.finish()?, ops, control)
}

fn subtract_members<O: RangeConstruction + ?Sized>(
    left: &[CanonicalRange<O::Identity>],
    right: &[CanonicalRange<O::Identity>],
    output: &mut ProductionVec<'_, CanonicalRange<O::Identity>>,
    ops: &O,
    control: &ProductionControl<'_>,
) -> Result<()> {
    let mut sources = left.iter().peekable();
    let mut cuts = right.iter().peekable();
    while let Some(original) = peek_nonempty(&mut sources, control)? {
        sources.next();
        let mut remainder: Option<Produced<CanonicalRange<O::Identity>>> = None;
        loop {
            control.check()?;
            let current = remainder.as_deref().unwrap_or(original);
            let difference = match peek_nonempty(&mut cuts, control)? {
                Some(cut) => Span::of(current).subtract(Span::of(cut), ops, control)?,
                None => Difference::Before,
            };
            match difference {
                Difference::Before => {
                    output.push_produced(match remainder {
                        Some(range) => range,
                        None => copy_range(original, control)?,
                    })?;
                    break;
                }
                Difference::After => {
                    cuts.next();
                }
                Difference::Overlapping { head, tail } => {
                    if let Some(head) = head {
                        output.push_produced(head.build(ops, control)?)?;
                    }
                    let Some(tail) = tail else { break };
                    let remaining = tail.build(ops, control)?;
                    if remaining.is_empty() {
                        break;
                    }
                    remainder = Some(remaining);
                    cuts.next();
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
