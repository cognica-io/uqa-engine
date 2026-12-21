//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Receive scalar network fields without consulting their storage encoding.

use super::{invalid, short, ColumnType, Produced, Reader, Result, SQLError, Value};
use uqa_core::{
    memory::ProductionVec, BitStringValue, LogSequenceNumber, TemporalValue, TupleIdentifier,
};

fn text_payload<'a>(bytes: &'a [u8], ty: &ColumnType) -> Result<&'a [u8]> {
    let message = match ty {
        ColumnType::JSONB => "unsupported jsonb version number",
        ColumnType::JSONPath => "unsupported jsonpath version number",
        _ => return Ok(bytes),
    };
    bytes
        .strip_prefix(&[super::super::JSON_WIRE_VERSION])
        .ok_or_else(|| invalid(message))
}

fn fixed<const N: usize>(bytes: &[u8]) -> Result<[u8; N]> {
    bytes.try_into().map_err(|_| {
        if bytes.len() < N {
            short()
        } else {
            invalid("incorrect binary data format")
        }
    })
}

impl Reader<'_, '_> {
    fn bits(&self, bytes: &[u8], ty: &ColumnType) -> Result<Produced<Value>> {
        let control = &self.control;
        let (size, data) = bytes.split_at_checked(4).ok_or_else(short)?;
        let bits = u32::from_be_bytes(fixed(size)?);
        let mut output = ProductionVec::new(*control);
        output.extend_from_slice(data)?;
        if let Some(last) = output.as_mut_slice().last_mut() {
            *last &= u8::MAX << (bits.wrapping_neg() % 8);
        }
        let (value, memory) =
            BitStringValue::try_from_packed_with_control(output.finish()?, bits, control)?
                .ok_or_else(|| invalid("invalid bit string"))?
                .into_parts();
        let value = control.finish(Value::BitString(value), memory)?;
        crate::assignment::conversion::convert_value_to_column_type_with_control(value, ty, control)
    }

    fn point(&self, bytes: &[u8]) -> Result<Produced<Value>> {
        let (x, y) = bytes.split_at_checked(size_of::<f64>()).ok_or_else(short)?;
        crate::expr::make_point(
            f64::from_be_bytes(fixed(x)?),
            f64::from_be_bytes(fixed(y)?),
            &self.control,
        )
    }

    pub(super) fn scalar(&self, bytes: &[u8], ty: &ColumnType) -> Result<Produced<Value>> {
        let control = &self.control;
        let value = match ty {
            ColumnType::Base(reference) => {
                return self.engine.receive_base_binary(reference, bytes, control)
            }
            ColumnType::SmallInteger => Value::Int(i16::from_be_bytes(fixed(bytes)?).into()),
            ColumnType::Integer => Value::Int(i32::from_be_bytes(fixed(bytes)?).into()),
            ColumnType::BigInteger => Value::Int(i64::from_be_bytes(fixed(bytes)?)),
            ColumnType::Oid
            | ColumnType::Xid
            | ColumnType::CommandId
            | ColumnType::Regproc
            | ColumnType::Regprocedure
            | ColumnType::Regoper
            | ColumnType::Regoperator
            | ColumnType::Regclass
            | ColumnType::Regnamespace
            | ColumnType::Regcollation
            | ColumnType::Regconfig
            | ColumnType::Regdictionary
            | ColumnType::Regrole
            | ColumnType::Regtype => Value::Int(u32::from_be_bytes(fixed(bytes)?).into()),
            ColumnType::Boolean => Value::Bool(fixed::<1>(bytes)?[0] != 0),
            ColumnType::InternalChar => {
                return Ok(crate::expr::internal_char::carrier_with_control(
                    fixed::<1>(bytes)?[0],
                    control,
                )?)
            }
            ColumnType::Void if bytes.is_empty() => Value::Void,
            ColumnType::Real => Value::Float(f32::from_be_bytes(fixed(bytes)?).into()),
            ColumnType::DoublePrecision => Value::Float(f64::from_be_bytes(fixed(bytes)?)),
            ColumnType::Point => return self.point(bytes),
            ColumnType::LogSequenceNumber => {
                Value::LogSequenceNumber(LogSequenceNumber(u64::from_be_bytes(fixed(bytes)?)))
            }
            ColumnType::TupleIdentifier => {
                Value::TupleIdentifier(TupleIdentifier::from_be_bytes(fixed(bytes)?))
            }
            ColumnType::Uuid => {
                let (text, memory) =
                    crate::expr::format_uuid_with_control(fixed(bytes)?, control)?.into_parts();
                return Ok(control.finish(Value::Str(text), memory)?);
            }
            ColumnType::Numeric { .. } => {
                let text = super::super::numeric::decode(bytes, control)?;
                return crate::expr::read_postgres_text_with_control(
                    Some(&text),
                    ty,
                    self.engine,
                    control,
                );
            }
            ColumnType::Bytea | ColumnType::Statistics(_) => {
                let mut output = ProductionVec::new(*control);
                output.extend_from_slice(bytes)?;
                let (data, memory) = output.finish()?.into_parts();
                return Ok(control.finish(Value::Bytes(data), memory)?);
            }
            ColumnType::Bit(_) | ColumnType::VarBit(_) => {
                return self.bits(bytes, ty);
            }
            ColumnType::Text
            | ColumnType::Varchar(_)
            | ColumnType::Character(_)
            | ColumnType::Bpchar
            | ColumnType::Name
            | ColumnType::RefCursor
            | ColumnType::Enum(_)
            | ColumnType::JSON
            | ColumnType::Xml
            | ColumnType::JSONB
            | ColumnType::JSONPath
            | ColumnType::PgNodeTree
            | ColumnType::Pseudo(crate::ast::ExpressionPseudoType::CString) => {
                let bytes = text_payload(bytes, ty)?;
                let text = std::str::from_utf8(bytes)
                    .ok()
                    .filter(|text| !text.contains('\0'))
                    .ok_or_else(|| SQLError::Routine {
                        sqlstate: "22021".into(),
                        message: "invalid byte sequence for encoding \"UTF8\"".into(),
                    })?;
                return crate::expr::read_postgres_text_with_control(
                    Some(text),
                    ty,
                    self.engine,
                    control,
                );
            }
            _ => {
                return temporal(bytes, ty).and_then(|v| {
                    Ok(control.finish(Value::Temporal(v), control.empty_reservation())?)
                })
            }
        };
        Ok(control.finish(value, control.empty_reservation())?)
    }
}

fn temporal(bytes: &[u8], ty: &ColumnType) -> Result<TemporalValue> {
    let temporal = match ty {
        ColumnType::Date => TemporalValue::from_postgres_date(i32::from_be_bytes(fixed(bytes)?)),
        ColumnType::Time | ColumnType::TimePrecision(_) => {
            TemporalValue::from_time_micros(i64::from_be_bytes(fixed(bytes)?))
        }
        ColumnType::TimeTz | ColumnType::TimeTzPrecision(_) => {
            let (micros, west) = bytes.split_at_checked(8).ok_or_else(short)?;
            let east = i32::from_be_bytes(fixed(west)?)
                .checked_neg()
                .ok_or_else(|| invalid("invalid time zone offset"))?;
            TemporalValue::from_time_tz_micros(i64::from_be_bytes(fixed(micros)?), east)
        }
        ColumnType::Timestamp
        | ColumnType::TimestampPrecision(_)
        | ColumnType::TimestampTz
        | ColumnType::TimestampTzPrecision(_) => TemporalValue::from_postgres_timestamp(
            i64::from_be_bytes(fixed(bytes)?),
            matches!(
                ty,
                ColumnType::TimestampTz | ColumnType::TimestampTzPrecision(_)
            ),
        ),
        ColumnType::Interval | ColumnType::IntervalWithFields { .. } => {
            let (micros, rest) = bytes.split_at_checked(8).ok_or_else(short)?;
            let (days, months) = rest.split_at_checked(4).ok_or_else(short)?;
            TemporalValue::from_interval_fields(
                i32::from_be_bytes(fixed(months)?),
                i32::from_be_bytes(fixed(days)?),
                i64::from_be_bytes(fixed(micros)?),
            )
        }
        _ => {
            return Err(SQLError::Routine {
                sqlstate: "42883".into(),
                message: format!(
                    "no binary input function available for type {}",
                    ty.display_name()
                ),
            })
        }
    };
    temporal.ok_or_else(|| SQLError::Routine {
        sqlstate: "22008".into(),
        message: "date/time field value out of range".into(),
    })
}
