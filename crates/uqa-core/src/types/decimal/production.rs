//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cast conversions transfer admitted decimal representations and quantize their decimal digits.

use super::arithmetic::IntegralRounding;
use super::coefficient::Coefficient;

use super::{DecimalRepr, DecimalValue, MAX_FRACTIONAL_DIGITS};
use crate::{
    memory::{Produced, ProductionControl, ProductionString},
    ValueRetentionError,
};

#[derive(Clone, Copy)]
enum Rounding {
    Nearest,
    Truncate,
    Up,
    Down,
}

impl DecimalValue {
    pub fn is_integral_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<bool, ValueRetentionError> {
        Ok(self
            .minimum_scale_with_control(control)?
            .map_or_else(|| self.is_infinite(), |scale| scale == 0))
    }

    /// The minimum number of fractional places required for an exact finite value.
    pub fn minimum_scale_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<u32>, ValueRetentionError> {
        control.check()?;
        let DecimalRepr::Finite { coefficient, scale } = self.repr() else {
            return Ok(None);
        };
        if *scale == 0 || coefficient.is_zero() {
            return Ok(Some(0));
        }
        let removed = match coefficient {
            Coefficient::Word(word) => {
                // A nonzero word has at most 39 digits.
                let mut word = *word;
                let mut removed = 0;
                while removed < *scale && word % 10 == 0 {
                    word /= 10;
                    removed += 1;
                }
                removed
            }
            Coefficient::Big(value) => {
                use super::format_budgeted::{big_digits_with_control, fractional_zeros};
                let digits = big_digits_with_control(value, control)?;
                fractional_zeros(&digits, *scale as usize, control)? as u32
            }
        };
        Ok(Some(scale - removed))
    }

    /// Remove only fractional zeros. The exact quotient has the same integer digits.
    pub fn trim_scale_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>, ValueRetentionError> {
        use super::{arithmetic_control, coefficient};

        let DecimalRepr::Finite { coefficient, scale } = self.repr() else {
            return self.clone_with_control(control);
        };
        let minimum = self
            .minimum_scale_with_control(control)?
            .expect("finite decimal");
        let removed = scale - minimum;
        if removed == 0 {
            return self.clone_with_control(control);
        }
        let reduced = match coefficient {
            Coefficient::Word(0) => Coefficient::word_produced(0, control)?,
            Coefficient::Word(word) => {
                Coefficient::word_produced(word / 10_i128.pow(removed), control)?
            }
            Coefficient::Big(value) => {
                let divisor = coefficient::power_of_ten(removed, control)?;
                Coefficient::produced(coefficient::divide(value, &divisor, control)?, control)?
            }
        };
        Ok(
            arithmetic_control::checked(arithmetic_control::finite(reduced, minimum, control))?
                .expect("removing fractional zeros preserves numeric bounds"),
        )
    }

    pub fn abs_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>, ValueRetentionError> {
        // abs clones one coefficient without changing its magnitude; the existing coefficient lease covers the copy and its boxed representation.
        let memory = control.reserve(self.retained_bytes())?;
        let repr = match self.repr() {
            DecimalRepr::Finite { coefficient, scale } => DecimalRepr::Finite {
                coefficient: coefficient.abs(),
                scale: *scale,
            },
            DecimalRepr::NegativeInfinity | DecimalRepr::PositiveInfinity => {
                DecimalRepr::PositiveInfinity
            }
            DecimalRepr::NaN => DecimalRepr::NaN,
        };
        control.finish(Self::with_repr(repr), memory)
    }

    pub fn ceil_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>, ValueRetentionError> {
        self.integral_round_with_control(IntegralRounding::Ceil, control)
    }

    pub fn floor_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>, ValueRetentionError> {
        self.integral_round_with_control(IntegralRounding::Floor, control)
    }

    pub(super) fn integral_round_with_control(
        &self,
        rounding: IntegralRounding,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>, ValueRetentionError> {
        let mode = match rounding {
            IntegralRounding::Ceil => Rounding::Up,
            IntegralRounding::Floor => Rounding::Down,
            IntegralRounding::Trunc => Rounding::Truncate,
        };
        Ok(self
            .quantize_with_rounding(0, mode, control)?
            .expect("zero decimal scale"))
    }

    pub fn negated_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>, ValueRetentionError> {
        let memory = control.reserve(self.retained_bytes())?;
        control.finish(self.negated(), memory)
    }

    pub fn clone_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>, ValueRetentionError> {
        let memory = control.reserve(self.retained_bytes())?;
        control.finish(self.clone(), memory)
    }

    pub fn from_i64_with_control(
        value: i64,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>, ValueRetentionError> {
        Self::from_i128_with_control(i128::from(value), control)
    }

    pub fn from_i128_with_control(
        value: i128,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>, ValueRetentionError> {
        // A primitive is a word coefficient, which retains only its boxed representation.
        let memory = control.reserve(size_of::<DecimalRepr>())?;
        control.finish(
            Self::with_repr(DecimalRepr::Finite {
                coefficient: Coefficient::from(value),
                scale: 0,
            }),
            memory,
        )
    }

    /// `PostgreSQL` converts float4 and float8 to numeric with `FLT_DIG` and `DBL_DIG`
    /// significant decimal digits. The exponent form rounds even at a halfway
    /// point. Removing fractional padding gives the display scale of %g.
    fn from_sql_float(
        value: f64,
        digits: u32,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        if !value.is_finite() {
            return Self::from_f64_lossy_with_control(value, control);
        }
        let precision = (digits - 1) as usize;
        let text = control.format(format_args!("{value:.precision$e}"))?;
        Self::parse_with_control(&text, control)?
            .map(|number| number.trim_scale_with_control(control))
            .transpose()
    }

    pub fn from_real_with_control(
        value: f32,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        Self::from_sql_float(f64::from(value), f32::DIGITS, control)
    }

    pub fn from_double_precision_with_control(
        value: f64,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        Self::from_sql_float(value, f64::DIGITS, control)
    }

    pub fn from_f64_lossy_with_control(
        value: f64,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        let text = control.format(format_args!("{value}"))?;
        let parsed = Self::parse_with_control(&text, control)?;
        Ok(parsed.filter(|parsed| value == 0.0 || !parsed.is_zero()))
    }

    /// Round once, then test the integral result against the complete unsigned range.
    pub fn to_u64_rounded_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<u64>, ValueRetentionError> {
        let Some(rounded) = self.round_to_scale_with_control(0, control)? else {
            return Ok(None);
        };
        Ok(match rounded.repr() {
            DecimalRepr::Finite {
                coefficient,
                scale: 0,
            } => coefficient.word().and_then(|word| u64::try_from(word).ok()),
            _ => None,
        })
    }

    pub fn to_i64_trunc_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<i64>, ValueRetentionError> {
        let text = self.to_sql_string_with_control(control)?;
        let integer = text.split_once('.').map_or(&**text, |(integer, _)| integer);
        let value = integer.parse().ok();
        control.check()?;
        Ok(value)
    }

    pub fn to_f64_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<f64>, ValueRetentionError> {
        control.check()?;
        match self.repr() {
            DecimalRepr::NegativeInfinity => Ok(Some(f64::NEG_INFINITY)),
            DecimalRepr::PositiveInfinity => Ok(Some(f64::INFINITY)),
            DecimalRepr::NaN => Ok(Some(f64::NAN)),
            DecimalRepr::Finite { .. } => {
                let text = self.to_sql_string_with_control(control)?;
                let value = text.parse::<f64>().ok().filter(|value| value.is_finite());
                control.check()?;
                Ok(value)
            }
        }
    }

    pub fn round_to_scale_with_control(
        &self,
        scale: i32,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        self.quantize_with_control(scale, true, control)
    }

    /// Truncate decimal digits using the same admitted quantizer as scale rounding.
    pub fn trunc_to_scale_with_control(
        &self,
        scale: i32,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        self.quantize_with_control(scale, false, control)
    }

    pub fn fits_precision_with_control(
        &self,
        precision: u32,
        scale: i32,
        control: &ProductionControl<'_>,
    ) -> Result<bool, ValueRetentionError> {
        control.check()?;
        let DecimalRepr::Finite {
            scale: value_scale, ..
        } = self.repr()
        else {
            return Ok(self.is_nan());
        };
        if scale == i32::MIN {
            return Ok(false);
        }
        let text = self.to_sql_string_with_control(control)?;
        let mut significant = 0_i64;
        for byte in text.bytes() {
            control.check()?;
            if byte.is_ascii_digit() && (significant != 0 || byte != b'0') {
                significant += 1;
            }
        }
        let digits = if significant == 0 {
            1
        } else {
            (significant + i64::from(scale) - i64::from(*value_scale)).max(1)
        };
        Ok(digits <= i64::from(precision))
    }

    pub(super) fn quantize_with_control(
        &self,
        target_scale: i32,
        round: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        self.quantize_with_rounding(
            target_scale,
            if round {
                Rounding::Nearest
            } else {
                Rounding::Truncate
            },
            control,
        )
    }

    fn quantize_with_rounding(
        &self,
        target_scale: i32,
        rounding: Rounding,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<Self>>, ValueRetentionError> {
        control.check()?;
        if !matches!(self.repr(), DecimalRepr::Finite { .. }) {
            return self.clone_with_control(control).map(Some);
        }
        if target_scale > MAX_FRACTIONAL_DIGITS as i32 || target_scale == i32::MIN {
            return Ok(None);
        }
        let text = self.to_sql_string_with_control(control)?;
        let unsigned = text.strip_prefix('-').unwrap_or(&text);
        let point = unsigned.find('.').unwrap_or(unsigned.len());
        let digits = unsigned.len() - usize::from(point != unsigned.len());
        let cutoff = point as i64 + i64::from(target_scale);
        let kept = usize::try_from(cutoff.max(0)).expect("bounded decimal scale");
        let digit = |index: usize| {
            unsigned
                .as_bytes()
                .get(index + usize::from(index >= point))
                .copied()
                .unwrap_or(b'0')
        };
        let round_up = match rounding {
            Rounding::Nearest => cutoff >= 0 && kept < digits && digit(kept) >= b'5',
            Rounding::Truncate => false,
            Rounding::Up | Rounding::Down => {
                let toward_infinity = match rounding {
                    Rounding::Up => !self.is_negative(),
                    Rounding::Down => self.is_negative(),
                    _ => unreachable!("directed integral rounding"),
                };
                let mut discarded_nonzero = false;
                for index in kept..digits {
                    control.check()?;
                    discarded_nonzero |= digit(index) != b'0';
                }
                toward_infinity && discarded_nonzero
            }
        };
        let mut increment = None;
        if round_up {
            for index in (0..kept).rev() {
                control.check()?;
                if digit(index) != b'9' {
                    increment = Some(index);
                    break;
                }
            }
        }
        let carry = round_up && increment.is_none();
        let mut coefficient = ProductionString::new(*control);
        if self.is_negative() {
            coefficient.push('-')?;
        }
        if carry {
            coefficient.push('1')?;
        }
        if kept == 0 && !carry {
            coefficient.push('0')?;
        }
        for index in 0..kept {
            let value = if carry || increment.is_some_and(|last| index > last) {
                b'0'
            } else if increment == Some(index) {
                digit(index) + 1
            } else {
                digit(index)
            };
            coefficient.push(char::from(value))?;
        }
        coefficient.push_str(&control.format(format_args!("e{}", -target_scale))?)?;
        Self::parse_with_control(&coefficient, control)
    }
}

#[cfg(test)]
mod tests;
