//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL current date/time values read from the owning execution context, and the transaction clock the thread's statement runs under.

use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;

use super::{age_between, coerce_temporal, EvalContext, Result, SQLError, TemporalValue, Value};

thread_local! {
    /// The start of the transaction whose statement the current thread executes, in Unix microseconds, while a [`TransactionClockScope`] is entered.
    static TRANSACTION_CLOCK: Cell<Option<i64>> = const { Cell::new(None) };
}

pub use uqa_core::clock_timestamp_micros;

/// The transaction start entered for the current thread, or `None` outside any statement.
#[must_use]
pub fn transaction_clock_micros() -> Option<i64> {
    TRANSACTION_CLOCK.get()
}

/// The transaction start the special date and time inputs `now`, `today`, `tomorrow` and `yesterday` resolve against, as `GetCurrentTransactionStartTimestamp` supplies it to the input functions; an evaluation outside any statement reads the wall clock.
#[must_use]
pub fn transaction_timestamp_or_clock() -> i64 {
    transaction_clock_micros().unwrap_or_else(clock_timestamp_micros)
}

/// Enters a transaction start for the current thread until it drops, restoring the clock entered before it. The engine enters its transaction timestamp at every statement boundary, and the parallel executor enters the dispatching thread's clock on each worker.
pub struct TransactionClockScope {
    previous: Option<i64>,
    _thread: PhantomData<Rc<()>>,
}

impl TransactionClockScope {
    /// Enter `micros` as the transaction start. Entering `None` runs the thread without a transaction clock, where evaluation reads the wall clock, as a worker does for work dispatched from a thread that had none.
    #[must_use]
    pub fn enter(micros: impl Into<Option<i64>>) -> Self {
        Self {
            previous: TRANSACTION_CLOCK.replace(micros.into()),
            _thread: PhantomData,
        }
    }
}

impl Drop for TransactionClockScope {
    fn drop(&mut self) {
        TRANSACTION_CLOCK.set(self.previous);
    }
}

use crate::catalog::builtin_routines::SessionValue;

fn timestamp_micros(context: Option<&EvalContext<'_>>, statement: bool) -> i64 {
    context
        .and_then(|context| context.engine)
        .and_then(|engine| {
            if statement {
                engine.statement_timestamp_micros()
            } else {
                engine.transaction_timestamp_micros()
            }
        })
        .or_else(|| (!statement).then(transaction_clock_micros).flatten())
        .unwrap_or_else(clock_timestamp_micros)
}

pub(super) fn session_value(
    op: SessionValue,
    context: Option<&EvalContext<'_>>,
) -> Option<Result<Value>> {
    let micros = match op {
        SessionValue::Random => return super::random::session_random(context?),
        SessionValue::TimeOfDay => {
            let now = clock_timestamp_micros();
            return Some((|| {
                let zone = context
                    .and_then(|ctx| ctx.engine)
                    .map(|engine| engine.runtime_parameter("TimeZone"))
                    .transpose()?
                    .flatten();
                timeofday(now, zone.as_deref().unwrap_or("UTC")).map(Value::Str)
            })());
        }
        SessionValue::Clock => clock_timestamp_micros(),
        SessionValue::Statement | SessionValue::Transaction => {
            timestamp_micros(context, op == SessionValue::Statement)
        }
    };
    Some(Ok(Value::Temporal(TemporalValue::TimestampTz {
        postgres_micros: micros - uqa_core::POSTGRES_EPOCH_MICROS,
    })))
}

pub(super) fn eval_current_time(
    name: &str,
    args: &[Value],
    context: Option<&EvalContext<'_>>,
) -> Option<Result<Value>> {
    if let ("age", [argument]) = (name, args) {
        return Some((|| {
            if matches!(argument, Value::Null) {
                return Ok(Value::Null);
            }
            let (_, local, _) = clock_parts(context)?;
            age_between(
                &TemporalValue::Timestamp {
                    postgres_micros: local.div_euclid(MICROS_PER_DAY) * MICROS_PER_DAY
                        - uqa_core::POSTGRES_EPOCH_MICROS,
                },
                &coerce_temporal(argument)?,
            )
        })());
    }
    let operation = crate::ast::SQLValueExpression::keyword(name)?;
    let result = clock_value(operation, context)?;
    if args.is_empty() {
        Some(result)
    } else {
        Some(Err(SQLError::BadArity {
            name: name.to_owned(),
            expected: "0".into(),
            actual: args.len(),
        }))
    }
}

const MICROS_PER_DAY: i64 = 86_400_000_000;

fn clock_parts(context: Option<&EvalContext<'_>>) -> Result<(i64, i64, i32)> {
    let utc = timestamp_micros(context, false);
    let offset = super::temporal_input::temporal_time_zone()
        .offset_at_micros(utc)
        .ok_or_else(|| SQLError::Internal("unavailable transaction time zone offset".into()))?;
    let local = utc
        .checked_add(i64::from(offset) * 1_000_000)
        .ok_or_else(|| SQLError::Internal("local transaction time out of range".into()))?;
    Ok((utc, local, offset))
}

pub(super) fn clock_value(
    operation: crate::ast::SQLValueExpression,
    context: Option<&EvalContext<'_>>,
) -> Option<Result<Value>> {
    use crate::ast::SQLValueExpression as F;
    if matches!(
        operation,
        F::CurrentCatalog
            | F::CurrentSchema
            | F::CurrentRole
            | F::User
            | F::SessionUser
            | F::CurrentUser
    ) {
        return None;
    }
    Some((|| {
        let (utc, local, offset) = clock_parts(context)?;
        let (time, precision) = match operation {
            F::CurrentDate => (
                TemporalValue::Date {
                    days: i32::try_from(local.div_euclid(MICROS_PER_DAY)).map_err(|_| {
                        SQLError::Internal("current date exceeds its day carrier".into())
                    })?,
                },
                None,
            ),
            F::CurrentTime(n) => (
                TemporalValue::TimeTz {
                    micros: local.rem_euclid(MICROS_PER_DAY),
                    offset_seconds: offset,
                },
                n,
            ),
            F::CurrentTimestamp(n) => (
                TemporalValue::TimestampTz {
                    postgres_micros: utc - uqa_core::POSTGRES_EPOCH_MICROS,
                },
                n,
            ),
            F::LocalTime(n) => (
                TemporalValue::Time {
                    micros: local.rem_euclid(MICROS_PER_DAY),
                },
                n,
            ),
            F::LocalTimestamp(n) => (
                TemporalValue::Timestamp {
                    postgres_micros: local - uqa_core::POSTGRES_EPOCH_MICROS,
                },
                n,
            ),
            _ => unreachable!("session value"),
        };
        let mut value = Value::Temporal(time);
        if let Some(n) = precision {
            super::casting::round_temporal_precision(&mut value, n)?;
        }
        Ok(value)
    })())
}

fn timeofday(unix_micros: i64, zone: &str) -> Result<String> {
    let (offset, abbreviation) =
        uqa_core::TemporalTimeZone::local_time_type_at(zone, unix_micros.div_euclid(1_000_000))
            .ok_or_else(|| SQLError::Routine {
                sqlstate: "22023".into(),
                message: format!("time zone \"{zone}\" not recognized"),
            })?;
    let local = TemporalValue::Timestamp {
        postgres_micros: unix_micros - uqa_core::POSTGRES_EPOCH_MICROS
            + i64::from(offset) * 1_000_000,
    };
    let mut text = super::format_temporal(&local, "Dy Mon DD HH24:MI:SS.US YYYY ")?;
    text.push_str(abbreviation);
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeofday_uses_the_session_zone_at_the_wall_clock_instant() {
        let winter = 1_704_153_600_123_456;
        let summer = 1_719_878_400_123_456;
        for (instant, zone, expected) in [
            (winter, "UTC", "Tue Jan 02 00:00:00.123456 2024 UTC"),
            (
                winter,
                "Asia/Kathmandu",
                "Tue Jan 02 05:45:00.123456 2024 +0545",
            ),
            (
                winter,
                "America/New_York",
                "Mon Jan 01 19:00:00.123456 2024 EST",
            ),
            (
                winter,
                "ABC5XYZ4,M3.2.0,M11.1.0",
                "Mon Jan 01 19:00:00.123456 2024 ABC",
            ),
            (
                summer,
                "ABC5XYZ4,M3.2.0,M11.1.0",
                "Mon Jul 01 20:00:00.123456 2024 XYZ",
            ),
            (
                winter,
                "<+05:30>-05:30",
                "Tue Jan 02 05:30:00.123456 2024 +05:30",
            ),
        ] {
            assert_eq!(timeofday(instant, zone).unwrap(), expected);
        }
    }

    #[test]
    fn temporal_coercion_uses_the_transaction_clock() {
        let _clock = TransactionClockScope::enter(90_123_456_789);
        for (input, micros) in [
            ("now", 90_123_456_789),
            ("today", 86_400_000_000),
            ("tomorrow", 172_800_000_000),
            ("yesterday", 0),
        ] {
            assert_eq!(
                coerce_temporal(&Value::Str(input.into())).unwrap(),
                TemporalValue::Timestamp {
                    postgres_micros: (micros) - uqa_core::POSTGRES_EPOCH_MICROS
                },
                "{input}"
            );
        }
    }

    #[test]
    fn temporal_comparisons_use_the_transaction_clock() {
        use crate::expr::{compare_with_control, values_equal_with_control};
        use uqa_core::memory::ProductionControl;
        let _clock = TransactionClockScope::enter(90_123_456_789);
        let control = ProductionControl::uncontrolled();
        let now = Value::Str("now".into());
        for temporal in [
            TemporalValue::Date { days: 1 },
            TemporalValue::Time {
                micros: 3_723_456_789,
            },
            TemporalValue::TimeTz {
                micros: 3_723_456_789,
                offset_seconds: 0,
            },
            TemporalValue::Timestamp {
                postgres_micros: (90_123_456_789) - uqa_core::POSTGRES_EPOCH_MICROS,
            },
            TemporalValue::TimestampTz {
                postgres_micros: (90_123_456_789) - uqa_core::POSTGRES_EPOCH_MICROS,
            },
        ] {
            let value = Value::Temporal(temporal);
            for (left, right) in [(&value, &now), (&now, &value)] {
                assert!(values_equal_with_control(left, right, &control).unwrap());
                assert_eq!(
                    compare_with_control(left, right, &control).unwrap(),
                    std::cmp::Ordering::Equal
                );
            }
        }
    }

    #[test]
    fn temporal_range_bounds_use_the_transaction_clock() {
        use crate::ast::RangeSubtype;
        use crate::expr::parse_range;
        let _clock = TransactionClockScope::enter(90_123_456_789);
        for (kind, expected) in [
            (
                RangeSubtype::Timestamp,
                TemporalValue::Timestamp {
                    postgres_micros: (90_123_456_789) - uqa_core::POSTGRES_EPOCH_MICROS,
                },
            ),
            (
                RangeSubtype::TimestampTz,
                TemporalValue::TimestampTz {
                    postgres_micros: (90_123_456_789) - uqa_core::POSTGRES_EPOCH_MICROS,
                },
            ),
        ] {
            let range = parse_range("[now,now]", kind).unwrap();
            assert_eq!(range.lower(), Some(&Value::Temporal(expected.clone())));
            assert_eq!(range.upper(), Some(&Value::Temporal(expected)));
            assert!(!range.is_empty());
        }
        let range = parse_range("[today,tomorrow)", RangeSubtype::Date).unwrap();
        assert_eq!(
            range.lower(),
            Some(&Value::Temporal(TemporalValue::Date { days: 1 }))
        );
        assert_eq!(
            range.upper(),
            Some(&Value::Temporal(TemporalValue::Date { days: 2 }))
        );
    }

    #[test]
    fn transaction_clock_scopes_nest_and_restore() {
        assert_eq!(transaction_clock_micros(), None);
        {
            let _outer = TransactionClockScope::enter(10);
            assert_eq!(transaction_clock_micros(), Some(10));
            assert_eq!(transaction_timestamp_or_clock(), 10);
            {
                let _inner = TransactionClockScope::enter(20);
                assert_eq!(transaction_clock_micros(), Some(20));
            }
            assert_eq!(transaction_clock_micros(), Some(10));
        }
        assert_eq!(transaction_clock_micros(), None);
        assert!(transaction_timestamp_or_clock() > 1_700_000_000_000_000);
    }
}
