//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Shared decimal arithmetic keeps each native coefficient kernel's admitted workspace with its result.

use num_bigint::BigInt;
use num_traits::Zero;

use super::{
    coefficient::{self, Coefficient},
    format_budgeted::{big_digits_with_control, coefficient_digits_with_control},
    DecimalRepr, DecimalValue, MAX_DISPLAY_SCALE, MAX_FRACTIONAL_DIGITS, MAX_INTEGER_DIGITS,
};
use crate::{
    memory::{Produced, ProductionControl},
    ValueRetentionError,
};

pub(super) enum Failure {
    Invalid,
    Retention(ValueRetentionError),
}

impl From<ValueRetentionError> for Failure {
    fn from(error: ValueRetentionError) -> Self {
        Self::Retention(error)
    }
}

pub(super) type Calculation<T> = Result<T, Failure>;

pub(super) fn checked<T>(result: Calculation<T>) -> Result<Option<T>, ValueRetentionError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(Failure::Invalid) => Ok(None),
        Err(Failure::Retention(error)) => Err(error),
    }
}

#[derive(Clone, Copy)]
enum Division {
    Rounded(Option<u32>),
    Truncated,
}

impl DecimalValue {
    pub fn checked_add_with_control(
        &self,
        rhs: &Self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        checked(self.add_controlled(rhs, control))
    }

    fn add_controlled(
        &self,
        rhs: &Self,
        control: &ProductionControl<'_>,
    ) -> Calculation<Produced<Self>> {
        use DecimalRepr::{Finite, NaN, NegativeInfinity, PositiveInfinity};
        control.check()?;
        match (self.repr(), rhs.repr()) {
            (NaN, _)
            | (_, NaN)
            | (PositiveInfinity, NegativeInfinity)
            | (NegativeInfinity, PositiveInfinity) => special(NaN, control),
            (PositiveInfinity, _) | (_, PositiveInfinity) => special(PositiveInfinity, control),
            (NegativeInfinity, _) | (_, NegativeInfinity) => special(NegativeInfinity, control),
            (
                Finite {
                    coefficient: left,
                    scale: left_scale,
                },
                Finite {
                    coefficient: right,
                    scale: right_scale,
                },
            ) => {
                let scale = (*left_scale).max(*right_scale);
                if let Some(sum) = word_sum(left, *left_scale, right, *right_scale, scale, false) {
                    return finite(Coefficient::word_produced(sum, control)?, scale, control);
                }
                let (left, right) = (left.big(), right.big());
                let left_aligned = aligned(&left, *left_scale, scale, control)?;
                let right_aligned = aligned(&right, *right_scale, scale, control)?;
                finite_big(
                    coefficient::add(
                        left_aligned.as_deref().unwrap_or(&left),
                        right_aligned.as_deref().unwrap_or(&right),
                        control,
                    )?,
                    scale,
                    control,
                )
            }
        }
    }

    pub fn checked_sub_with_control(
        &self,
        rhs: &Self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        if let (
            DecimalRepr::Finite {
                coefficient: left,
                scale: left_scale,
            },
            DecimalRepr::Finite {
                coefficient: right,
                scale: right_scale,
            },
        ) = (self.repr(), rhs.repr())
        {
            let scale = (*left_scale).max(*right_scale);
            if let Some(difference) = word_sum(left, *left_scale, right, *right_scale, scale, true)
            {
                control.check()?;
                return checked(
                    Coefficient::word_produced(difference, control)
                        .map_err(Failure::from)
                        .and_then(|coefficient| finite(coefficient, scale, control)),
                );
            }
        }
        let rhs = rhs.negated_with_control(control)?;
        self.checked_add_with_control(&rhs, control)
    }

    pub fn checked_mul_with_control(
        &self,
        rhs: &Self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        checked(self.multiply_controlled(rhs, control))
    }

    fn multiply_controlled(
        &self,
        rhs: &Self,
        control: &ProductionControl<'_>,
    ) -> Calculation<Produced<Self>> {
        control.check()?;
        if self.is_nan() || rhs.is_nan() {
            return special(DecimalRepr::NaN, control);
        }
        if self.is_infinite() || rhs.is_infinite() {
            if self.is_zero() || rhs.is_zero() {
                return special(DecimalRepr::NaN, control);
            }
            return infinity(self.sign() * rhs.sign(), control);
        }
        let (
            DecimalRepr::Finite {
                coefficient: left,
                scale: left_scale,
            },
            DecimalRepr::Finite {
                coefficient: right,
                scale: right_scale,
            },
        ) = (self.repr(), rhs.repr())
        else {
            unreachable!("special numeric handled above")
        };
        let scale = left_scale
            .checked_add(*right_scale)
            .ok_or(Failure::Invalid)?;
        if scale <= MAX_FRACTIONAL_DIGITS {
            if let Some(product) = left
                .word()
                .zip(right.word())
                .and_then(|(left, right)| left.checked_mul(right))
            {
                return finite(
                    Coefficient::word_produced(product, control)?,
                    scale,
                    control,
                );
            }
        }
        let coefficient = coefficient::multiply(&left.big(), &right.big(), control)?;
        if scale <= MAX_FRACTIONAL_DIGITS {
            return finite_big(coefficient, scale, control);
        }
        let divisor = coefficient::power_of_ten(scale - MAX_FRACTIONAL_DIGITS, control)?;
        let coefficient = divide_rounded(&coefficient, &divisor, control)?;
        finite_big(coefficient, MAX_FRACTIONAL_DIGITS, control)
    }

    pub fn checked_div_to_scale_with_control(
        &self,
        rhs: &Self,
        result_scale: u32,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        checked(self.divide_controlled(rhs, Division::Rounded(Some(result_scale)), control))
    }

    pub fn checked_div_postgres_with_control(
        &self,
        rhs: &Self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        checked(self.divide_controlled(rhs, Division::Rounded(None), control))
    }

    /// The integral quotient, with truncation toward zero at the exact coefficient boundary.
    pub fn checked_div_trunc_with_control(
        &self,
        rhs: &Self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        checked(self.divide_controlled(rhs, Division::Truncated, control))
    }

    fn divide_controlled(
        &self,
        rhs: &Self,
        mode: Division,
        control: &ProductionControl<'_>,
    ) -> Calculation<Produced<Self>> {
        control.check()?;
        if matches!(mode, Division::Rounded(Some(scale)) if scale > MAX_FRACTIONAL_DIGITS) {
            return Err(Failure::Invalid);
        }
        if self.is_nan() || rhs.is_nan() || (self.is_infinite() && rhs.is_infinite()) {
            return special(DecimalRepr::NaN, control);
        }
        if rhs.is_zero() {
            return Err(Failure::Invalid);
        }
        if self.is_infinite() {
            return infinity(self.sign() * rhs.sign(), control);
        }
        if rhs.is_infinite() {
            return Ok(Self::from_i64_with_control(0, control)?);
        }
        let (
            DecimalRepr::Finite {
                coefficient: dividend,
                scale: dividend_scale,
            },
            DecimalRepr::Finite {
                coefficient: divisor,
                scale: divisor_scale,
            },
        ) = (self.repr(), rhs.repr())
        else {
            unreachable!("special numeric handled above")
        };
        let result_scale = match mode {
            Division::Rounded(Some(scale)) => scale,
            Division::Rounded(None) => {
                postgres_div_scale(self, rhs, control)?.min(MAX_FRACTIONAL_DIGITS)
            }
            Division::Truncated => 0,
        };
        let shift =
            i64::from(*divisor_scale) + i64::from(result_scale) - i64::from(*dividend_scale);
        let (dividend, divisor) = (dividend.big(), divisor.big());
        let (numerator, denominator) = if shift >= 0 {
            let power = coefficient::power_of_ten(
                u32::try_from(shift).map_err(|_| Failure::Invalid)?,
                control,
            )?;
            (
                coefficient::multiply(&dividend, &power, control)?,
                coefficient::clone(&divisor, control)?,
            )
        } else {
            let power = coefficient::power_of_ten(
                u32::try_from(shift.checked_neg().ok_or(Failure::Invalid)?)
                    .map_err(|_| Failure::Invalid)?,
                control,
            )?;
            (
                coefficient::clone(&dividend, control)?,
                coefficient::multiply(&divisor, &power, control)?,
            )
        };
        let quotient = match mode {
            Division::Rounded(_) => divide_rounded(&numerator, &denominator, control)?,
            Division::Truncated => coefficient::divide(&numerator, &denominator, control)?,
        };
        finite_big(quotient, result_scale, control)
    }

    pub fn checked_rem_with_control(
        &self,
        rhs: &Self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        checked(self.remainder_controlled(rhs, control))
    }

    fn remainder_controlled(
        &self,
        rhs: &Self,
        control: &ProductionControl<'_>,
    ) -> Calculation<Produced<Self>> {
        control.check()?;
        if rhs.is_zero() {
            return Err(Failure::Invalid);
        }
        if self.is_nan() || rhs.is_nan() || self.is_infinite() {
            return special(DecimalRepr::NaN, control);
        }
        if rhs.is_infinite() {
            return Ok(self.clone_with_control(control)?);
        }
        self.aligned_integers(rhs, control, |left, right, control| {
            Ok(coefficient::remainder(left, right, control)?)
        })
    }

    pub fn checked_gcd_with_control(
        &self,
        rhs: &Self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        checked(self.aligned_integers(rhs, control, greatest_common_divisor))
    }

    pub fn checked_lcm_with_control(
        &self,
        rhs: &Self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        checked(self.aligned_integers(rhs, control, |left, right, control| {
            if left.is_zero() || right.is_zero() {
                return Ok(coefficient::from_i64(0, control)?);
            }
            let gcd = greatest_common_divisor(left, right, control)?;
            let reduced = coefficient::divide(left, &gcd, control)?;
            let multiple = coefficient::multiply(&reduced, right, control)?;
            Ok(coefficient::absolute(&multiple, control)?)
        }))
    }

    // Each unit of either aligned integer is 10^(-scale). Remainder, GCD and LCM retain this unit.
    fn aligned_integers(
        &self,
        rhs: &Self,
        control: &ProductionControl<'_>,
        operation: impl FnOnce(
            &BigInt,
            &BigInt,
            &ProductionControl<'_>,
        ) -> Calculation<Produced<BigInt>>,
    ) -> Calculation<Produced<Self>> {
        control.check()?;
        let (
            DecimalRepr::Finite {
                coefficient: left,
                scale: left_scale,
            },
            DecimalRepr::Finite {
                coefficient: right,
                scale: right_scale,
            },
        ) = (self.repr(), rhs.repr())
        else {
            return special(DecimalRepr::NaN, control);
        };
        let scale = (*left_scale).max(*right_scale);
        let (left, right) = (left.big(), right.big());
        let left_aligned = aligned(&left, *left_scale, scale, control)?;
        let right_aligned = aligned(&right, *right_scale, scale, control)?;
        finite_big(
            operation(
                left_aligned.as_deref().unwrap_or(&left),
                right_aligned.as_deref().unwrap_or(&right),
                control,
            )?,
            scale,
            control,
        )
    }
}

fn greatest_common_divisor(
    left: &BigInt,
    right: &BigInt,
    control: &ProductionControl<'_>,
) -> Calculation<Produced<BigInt>> {
    let mut a = coefficient::absolute(left, control)?;
    let mut b = coefficient::absolute(right, control)?;
    while !b.is_zero() {
        let remainder = coefficient::remainder(&a, &b, control)?;
        a = b;
        b = remainder;
    }
    Ok(a)
}

/// A finite value from a kernel's arbitrary-precision result; a result that fits a word retains no limb allocation.
pub(super) fn finite_big(
    value: Produced<BigInt>,
    scale: u32,
    control: &ProductionControl<'_>,
) -> Calculation<Produced<DecimalValue>> {
    finite(Coefficient::produced(value, control)?, scale, control)
}

pub(super) fn finite(
    value: Produced<Coefficient>,
    scale: u32,
    control: &ProductionControl<'_>,
) -> Calculation<Produced<DecimalValue>> {
    if scale > MAX_FRACTIONAL_DIGITS {
        return Err(Failure::Invalid);
    }
    // A word has at most 39 digits, far below the integer digit limit.
    if let Coefficient::Big(coefficient) = &*value {
        if integer_digits_may_exceed_limit(coefficient, scale) {
            let digits = big_digits_with_control(coefficient, control)?;
            if digits.len().saturating_sub(scale as usize) > MAX_INTEGER_DIGITS {
                return Err(Failure::Invalid);
            }
        }
    }
    let header = control.reserve(size_of::<DecimalRepr>())?;
    let (coefficient, memory) = value.into_parts();
    Ok(control.finish(
        DecimalValue::with_repr(DecimalRepr::Finite { coefficient, scale }),
        control.combine(memory, header),
    )?)
}

pub(super) fn special(
    repr: DecimalRepr,
    control: &ProductionControl<'_>,
) -> Calculation<Produced<DecimalValue>> {
    debug_assert!(!matches!(repr, DecimalRepr::Finite { .. }));
    let memory = control.reserve(size_of::<DecimalRepr>())?;
    Ok(control.finish(DecimalValue::with_repr(repr), memory)?)
}

pub(super) fn infinity(
    sign: i8,
    control: &ProductionControl<'_>,
) -> Calculation<Produced<DecimalValue>> {
    special(
        if sign < 0 {
            DecimalRepr::NegativeInfinity
        } else {
            DecimalRepr::PositiveInfinity
        },
        control,
    )
}

/// Whether a coefficient's decimal digits, less `scale` fractional digits, can exceed the integer digit limit. A value with `b` significant bits has at most `floor(b * log10(2)) + 1` digits, and 30103/100000 bounds `log10(2)` from above, so only a value near the limit needs its exact digit count.
fn integer_digits_may_exceed_limit(coefficient: &BigInt, scale: u32) -> bool {
    let bits = u128::from(coefficient.bits());
    let digits = bits.saturating_mul(30_103) / 100_000 + 1;
    digits.saturating_sub(u128::from(scale)) > MAX_INTEGER_DIGITS as u128
}

/// The coefficient at `target_scale`, or `None` when the scale already matches and the coefficient can be used as it is. A power of ten that fits in a machine word multiplies the coefficient directly.
/// The exact sum or difference of two machine-word coefficients aligned to `scale`, when it fits 128 bits.
fn word_sum(
    left: &Coefficient,
    left_scale: u32,
    right: &Coefficient,
    right_scale: u32,
    scale: u32,
    subtract: bool,
) -> Option<i128> {
    let left = left.aligned_word(left_scale, scale)?;
    let right = right.aligned_word(right_scale, scale)?;
    if subtract {
        left.checked_sub(right)
    } else {
        left.checked_add(right)
    }
}

fn aligned(
    value: &BigInt,
    source_scale: u32,
    target_scale: u32,
    control: &ProductionControl<'_>,
) -> Calculation<Option<Produced<BigInt>>> {
    let power = target_scale - source_scale;
    if power == 0 {
        return Ok(None);
    }
    if let Some(factor) = 10_u64.checked_pow(power) {
        return Ok(Some(coefficient::multiply_by_word(value, factor, control)?));
    }
    let power = coefficient::power_of_ten(power, control)?;
    Ok(Some(coefficient::multiply(value, &power, control)?))
}

pub(super) fn divide_rounded(
    numerator: &BigInt,
    denominator: &BigInt,
    control: &ProductionControl<'_>,
) -> Calculation<Produced<BigInt>> {
    if denominator.is_zero() {
        return Err(Failure::Invalid);
    }
    let quotient = coefficient::divide(numerator, denominator, control)?;
    let remainder = coefficient::remainder(numerator, denominator, control)?;
    if remainder.is_zero() {
        return Ok(quotient);
    }
    let remainder_abs = coefficient::absolute(&remainder, control)?;
    let two = coefficient::from_i64(2, control)?;
    let doubled = coefficient::multiply(&remainder_abs, &two, control)?;
    let denominator_abs = coefficient::absolute(denominator, control)?;
    if *doubled < *denominator_abs {
        return Ok(quotient);
    }
    let sign = coefficient::from_i64(
        if numerator.sign() == denominator.sign() {
            1
        } else {
            -1
        },
        control,
    )?;
    Ok(coefficient::add(&quotient, &sign, control)?)
}

fn postgres_div_scale(
    dividend: &DecimalValue,
    divisor: &DecimalValue,
    control: &ProductionControl<'_>,
) -> Calculation<u32> {
    const MIN_SIGNIFICANT_DIGITS: i32 = 16;
    const DECIMAL_DIGITS_PER_GROUP: i32 = 4;
    let Some((dividend_weight, dividend_first_digit, dividend_scale)) =
        numeric_group_head(dividend, control)?
    else {
        return Ok(0);
    };
    let Some((divisor_weight, divisor_first_digit, divisor_scale)) =
        numeric_group_head(divisor, control)?
    else {
        return Ok(0);
    };
    let mut quotient_weight = dividend_weight - divisor_weight;
    if dividend_first_digit <= divisor_first_digit {
        quotient_weight -= 1;
    }
    let selected = MIN_SIGNIFICANT_DIGITS - quotient_weight * DECIMAL_DIGITS_PER_GROUP;
    Ok(selected
        .max(i32::try_from(dividend_scale).unwrap_or(i32::MAX))
        .max(i32::try_from(divisor_scale).unwrap_or(i32::MAX))
        .max(0)
        .min(MAX_DISPLAY_SCALE as i32) as u32)
}

pub(super) fn numeric_group_head(
    value: &DecimalValue,
    control: &ProductionControl<'_>,
) -> Result<Option<(i32, u32, u32)>, ValueRetentionError> {
    control.check()?;
    let DecimalRepr::Finite { coefficient, scale } = value.repr() else {
        return Ok(None);
    };
    if coefficient.is_zero() {
        return Ok(Some((0, 0, *scale)));
    }
    let digits = coefficient_digits_with_control(coefficient, control)?;
    let decimal_weight = i32::try_from(digits.len())
        .unwrap_or(i32::MAX)
        .saturating_sub(i32::try_from(*scale).unwrap_or(i32::MAX))
        .saturating_sub(1);
    let group_weight = decimal_weight.div_euclid(4);
    let leading_width = usize::try_from(decimal_weight - group_weight * 4 + 1).unwrap_or(4);
    let mut first_digit = digits
        .iter()
        .rev()
        .take(leading_width)
        .fold(0_u32, |number, digit| number * 10 + u32::from(*digit));
    for _ in digits.len().min(leading_width)..leading_width {
        first_digit *= 10;
    }
    Ok(Some((group_weight, first_digit, *scale)))
}

#[cfg(test)]
mod tests;
