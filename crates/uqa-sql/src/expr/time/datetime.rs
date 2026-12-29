//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Calendar differences, fixed-duration timestamp bins and timestamp conversions.

use super::{
    datetime_out_of_range, float_to_i64_rounded, TemporalValue, MICROS_PER_DAY, MICROS_PER_SECOND,
};
use crate::catalog::builtin_routines::datetime::DateTimeOperation;
use crate::expr::{
    conversion::{to_f64_with_control, value_to_string_with_control},
    EngineHook, Result, SQLError,
};
use uqa_core::{
    memory::{Produced, ProductionControl},
    Value,
};

pub(in crate::expr) fn datetime(
    operation: DateTimeOperation,
    args: &[Value],
    engine: Option<&dyn EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    use DateTimeOperation as Op;
    control.check()?;
    let result = if args.iter().any(|v| matches!(v, Value::Null)) {
        Value::Null
    } else {
        match (operation, args) {
            (Op::TransactionIDDistance, [Value::Int(id)]) => {
                let xid = u32::try_from(*id)
                    .map_err(|_| SQLError::Internal("invalid XID datum".into()))?;
                let latest = engine
                    .ok_or_else(|| {
                        SQLError::Unsupported("transaction IDs require a database session".into())
                    })?
                    .stable_latest_xid()?;
                Value::Int(i64::from(transaction_age(latest, xid)))
            }
            (Op::SymbolicInterval, [later, earlier]) => super::age_between(
                &super::coerce_temporal_with_control(later, control)?,
                &super::coerce_temporal_with_control(earlier, control)?,
            )?,
            (Op::SymbolicIntervalAtMidnight, [earlier]) => super::age_at_midnight(
                crate::expr::current_time::transaction_midnight(engine)?,
                &super::coerce_temporal_with_control(earlier, control)?,
            )?,
            (
                Op::Bin,
                [Value::Temporal(stride), Value::Temporal(source), Value::Temporal(origin)],
            ) => Value::Temporal(bin(stride, source, origin)?),
            (Op::Epoch, [seconds]) => {
                Value::Temporal(epoch(to_f64_with_control(seconds, control)?)?)
            }
            (Op::ParseDate | Op::ParseTimestamp, [input, template]) => {
                let parse = |text: &str, picture: &str| {
                    if operation == Op::ParseDate {
                        super::parse_date(text, picture, control).map(Value::Temporal)
                    } else {
                        super::format::parse_timestamp(text, picture, engine, control)
                    }
                };
                if let (Value::Str(text), Value::Str(picture)) = (input, template) {
                    parse(text, picture)?
                } else {
                    let text = value_to_string_with_control(input, control)?;
                    let picture = value_to_string_with_control(template, control)?;
                    parse(&text, &picture)?
                }
            }
            _ => {
                return Err(SQLError::TypeMismatch(
                    "invalid date or timestamp arguments".into(),
                ))
            }
        }
    };
    Ok(control.finish(result, control.empty_reservation())?)
}

fn transaction_age(latest: u32, xid: u32) -> i32 {
    if xid < crate::catalog::type_metadata::FIRST_TRANSACTION_XID {
        i32::MAX
    } else {
        latest.wrapping_sub(xid).cast_signed()
    }
}

fn epoch(secs: f64) -> Result<TemporalValue> {
    if secs.is_nan() {
        return Err(SQLError::Routine {
            sqlstate: "22008".into(),
            message: "timestamp cannot be NaN".into(),
        });
    }
    if secs.is_infinite() {
        let infinity = if secs.is_sign_negative() {
            uqa_core::TemporalInfinity::Negative
        } else {
            uqa_core::TemporalInfinity::Positive
        };
        return Ok(infinity.timestamp_tz());
    }
    let postgres_micros = float_to_i64_rounded(
        ((secs - (uqa_core::POSTGRES_EPOCH_MICROS / MICROS_PER_SECOND) as f64)
            * MICROS_PER_SECOND as f64)
            .round_ties_even(),
        "timestamp",
    )?;
    TemporalValue::from_postgres_timestamp(postgres_micros, true)
        .ok_or_else(|| datetime_out_of_range("timestamp"))
}

fn bin(
    stride: &TemporalValue,
    source: &TemporalValue,
    origin: &TemporalValue,
) -> Result<TemporalValue> {
    if !source.is_finite() {
        return Ok(source.clone());
    }
    if !origin.is_finite() {
        return Err(datetime_out_of_range("origin"));
    }
    if !stride.is_finite() {
        return Err(SQLError::Routine {
            sqlstate: "22008".into(),
            message: "timestamps cannot be binned into infinite intervals".into(),
        });
    }
    let TemporalValue::Interval {
        months,
        days,
        micros,
    } = stride
    else {
        return Err(SQLError::TypeMismatch(
            "date_bin requires an interval".into(),
        ));
    };
    if *months != 0 {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "timestamps cannot be binned into intervals containing months or years".into(),
        });
    }
    let stride = i64::from(*days)
        .checked_mul(MICROS_PER_DAY)
        .and_then(|n| n.checked_add(*micros))
        .ok_or_else(|| datetime_out_of_range("interval"))?;
    if stride <= 0 {
        return Err(SQLError::Routine {
            sqlstate: "22008".into(),
            message: "stride must be greater than zero".into(),
        });
    }
    let time = super::temporal_timestamp_micros(source)?;
    let offset = time
        .checked_sub(super::temporal_timestamp_micros(origin)?)
        .ok_or_else(|| datetime_out_of_range("interval"))?;
    // The Euclidean remainder is the distance from the preceding boundary, even before the origin.
    time.checked_sub(offset.rem_euclid(stride))
        .and_then(|value| {
            TemporalValue::from_postgres_timestamp(
                value,
                matches!(source, TemporalValue::TimestampTz { .. }),
            )
        })
        .ok_or_else(|| datetime_out_of_range("timestamp"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transaction_age_uses_signed_distance_and_permanent_ids() {
        use crate::catalog::type_metadata::FIRST_TRANSACTION_XID as first;
        for special in 0..first {
            assert_eq!(transaction_age(first, special), i32::MAX);
        }
        assert_eq!(transaction_age(first, first), 0);
        assert_eq!(transaction_age(first, first + 1), -1);
        assert_eq!(transaction_age(first, u32::MAX), first.cast_signed() + 1);
        assert_eq!(transaction_age(u32::MAX, first), -first.cast_signed() - 1);
        assert_eq!(transaction_age(first + (1 << 31), first), i32::MIN);
    }

    #[test]
    fn date_bin_floors_signed_offsets_and_preserves_timestamp_types() {
        for zoned in [false, true] {
            let ts = |v| TemporalValue::from_postgres_timestamp(v, zoned).unwrap();
            for width in [1, 7, 15 * 60 * MICROS_PER_SECOND, MICROS_PER_DAY] {
                let stride = TemporalValue::Interval {
                    months: 0,
                    days: 1,
                    micros: width - MICROS_PER_DAY,
                };
                for origin in [-17, 0, 32] {
                    for delta in [
                        -2 * width,
                        -width - 1,
                        -width,
                        -1,
                        0,
                        1,
                        width - 1,
                        width,
                        width + 1,
                    ] {
                        let input = origin + delta;
                        let result = bin(&stride, &ts(input), &ts(origin)).unwrap();
                        let start = super::super::temporal_timestamp_micros(&result).unwrap();
                        assert_eq!(result, ts(start));
                        assert_eq!((start - origin) % width, 0);
                        assert!(start <= input && input < start + width);
                    }
                }
            }
        }
    }

    #[test]
    fn date_bin_checks_infinities_before_finite_arithmetic() {
        let infinity = uqa_core::TemporalInfinity::Positive.timestamp();
        let finite = TemporalValue::from_postgres_timestamp(0, false).unwrap();
        for (months, days, micros, state) in [
            (1, 0, 0, "0A000"),
            (0, 0, 0, "22008"),
            (0, -1, 1, "22008"),
            (0, i32::MAX, 0, "22008"),
            (0, 1, i64::MAX, "22008"),
        ] {
            let stride = TemporalValue::Interval {
                months,
                days,
                micros,
            };
            assert_eq!(bin(&stride, &infinity, &infinity).unwrap(), infinity);
            assert_eq!(
                bin(&stride, &finite, &infinity).unwrap_err().sqlstate(),
                Some("22008")
            );
            assert_eq!(
                bin(&stride, &finite, &finite).unwrap_err().sqlstate(),
                Some(state)
            );
        }
    }
}
