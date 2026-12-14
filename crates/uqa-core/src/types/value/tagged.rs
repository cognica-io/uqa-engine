//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Tagged value recognition validates borrowed shapes before moving decoded buffers.

use super::{ArrayValue, BTreeMap, TemporalValue, Value};
use crate::{
    memory::{Budgeted, Produced, ProductionControl},
    types::work::{inline, Work},
    CancellationToken, EnumLabelKey, EnumValue, LegacyVectorKind, LegacyVectorValue,
    ValueRetentionError,
};

mod allocation;
use allocation::Workspace;
mod bit_string;
mod record;
mod row;

fn int_field<T: TryFrom<i64>>(map: &BTreeMap<String, Value>, key: &str) -> Option<T> {
    match map.get(key)? {
        Value::Int(number) => T::try_from(*number).ok(),
        _ => None,
    }
}

fn tagged_temporal_value(tag: &str, map: &BTreeMap<String, Value>) -> Option<TemporalValue> {
    match tag {
        "date" if map.len() == 2 => Some(TemporalValue::Date {
            days: int_field(map, "days")?,
        }),
        "time" if map.len() == 2 => Some(TemporalValue::Time {
            micros: int_field(map, "micros")?,
        }),
        "time_tz" if map.len() == 3 => Some(TemporalValue::TimeTz {
            micros: int_field(map, "micros")?,
            offset_seconds: int_field::<i32>(map, "offset_minutes")?.checked_mul(60)?,
        }),
        "time_tz_seconds" if map.len() == 3 => Some(TemporalValue::TimeTz {
            micros: int_field(map, "micros")?,
            offset_seconds: int_field(map, "offset_seconds")?,
        }),
        "timestamp" if map.len() == 2 => Some(TemporalValue::Timestamp {
            postgres_micros: crate::types::temporal::serialization::legacy_timestamp(int_field(
                map, "micros",
            )?)?,
        }),
        "timestamp_tz" if map.len() == 2 => Some(TemporalValue::TimestampTz {
            postgres_micros: crate::types::temporal::serialization::legacy_timestamp(int_field(
                map, "micros",
            )?)?,
        }),
        "postgres_timestamp" if map.len() == 2 => Some(TemporalValue::Timestamp {
            postgres_micros: int_field(map, "postgres_micros")?,
        }),
        "postgres_timestamp_tz" if map.len() == 2 => Some(TemporalValue::TimestampTz {
            postgres_micros: int_field(map, "postgres_micros")?,
        }),
        "interval" if map.len() == 4 => Some(TemporalValue::Interval {
            months: int_field(map, "months")?,
            days: int_field(map, "days")?,
            micros: int_field(map, "micros")?,
        }),
        _ => None,
    }
}

/// Consume a recognized tagged map without cloning its decoded payload. Invalid tags retain every original field and value.
pub(super) fn value_from_tagged_map(map: BTreeMap<String, Value>) -> Result<Value, String> {
    let control = ProductionControl::uncontrolled();
    let map = control.finish(map, None).expect("ordinary tagged map");
    inline(value_from_tagged_fields(map, control, &mut ()))
        .map(|value| value.into_uncontrolled().expect("ordinary tagged value"))
        .map_err(|error| error.to_string())
}

#[cfg(test)]
pub(super) fn value_from_tagged_map_budgeted(
    map: Budgeted<BTreeMap<String, Value>>,
    cancellation: &CancellationToken,
) -> Result<Budgeted<Value>, ValueRetentionError> {
    value_from_tagged_map_scoped(map, cancellation, cancellation)
}

/// The input lease includes live map entries, key capacities and nested value payloads. Reserve new tag representations before allocation under both cancellation owners, then retain only the resulting value's payload.
pub(super) fn value_from_tagged_map_scoped(
    map: Budgeted<BTreeMap<String, Value>>,
    cancellation: &CancellationToken,
    invoking: &CancellationToken,
) -> Result<Budgeted<Value>, ValueRetentionError> {
    let (map, reservation) = map.into_parts();
    let memory = reservation.budget().clone();
    let control = ProductionControl::new(&memory, cancellation, invoking);
    let map = control.finish(map, Some(reservation))?;
    inline(value_from_tagged_fields(map, control, &mut ()))
        .map(|value| value.into_budgeted().expect("controlled tagged value"))
}

pub(super) async fn value_from_tagged_fields<W: Work>(
    map: Produced<BTreeMap<String, Value>>,
    control: ProductionControl<'_>,
    work: &mut W,
) -> Result<Produced<Value>, W::Error> {
    let (map, memory) = map.into_parts();
    let mut workspace = Workspace::new(memory, control);
    let value = convert(map, &mut workspace, work).await?;
    let retained = workspace.retained(&value, work).await?;
    control.finish(value, retained).map_err(Into::into)
}

async fn convert<W: Work>(
    mut map: BTreeMap<String, Value>,
    workspace: &mut Workspace<'_>,
    work: &mut W,
) -> Result<Value, W::Error> {
    workspace.checkpoint(work).await?;
    let Some(Value::Str(tag)) = map.get("$uqa_type") else {
        return Ok(Value::Map(map));
    };
    if let Some(value) = tagged_temporal_value(tag, &map) {
        return Ok(Value::Temporal(value));
    }
    match tag.as_str() {
        super::LOG_SEQUENCE_NUMBER_TAG => {
            return Ok(Value::LogSequenceNumber(decoded_log_sequence_number(&map)?));
        }
        super::TUPLE_IDENTIFIER_TAG => {
            return Ok(Value::TupleIdentifier(decoded_tuple_identifier(&map)?));
        }
        "bit_string" => {
            return bit_string::decode(&map, workspace, work)
                .await
                .map(Value::BitString)
        }
        "void" if map.len() == 1 => return Ok(Value::Void),
        "float_bits" if map.len() == 2 => {
            if let Some(Value::Str(hex)) = map.get("hex") {
                if let Some(value) = super::nonfinite::decode(hex) {
                    return Ok(Value::Float(value));
                }
            }
        }
        "decimal" => {
            if let Some(Value::Str(text)) = map.get("value") {
                if let Some(value) = workspace.decimal(text, work).await? {
                    return Ok(Value::Decimal(value));
                }
            }
        }
        "fixed_char" | "json" | "jsonb" if map.len() == 2 => {
            let wrap = match tag.as_str() {
                "fixed_char" => Value::FixedChar,
                "json" => Value::Json,
                _ => Value::JsonB,
            };
            if matches!(map.get("value"), Some(Value::Str(_))) {
                let Some(Value::Str(text)) = map.remove("value") else {
                    unreachable!("text tag was validated");
                };
                return Ok(wrap(text));
            }
        }
        "bytes" if map.len() == 2 => {
            if let Some(Value::Str(hex)) = map.get("hex") {
                if let Some(bytes) = decode_hex_bytes(hex, workspace, work).await? {
                    return Ok(Value::Bytes(bytes));
                }
            }
        }
        "datum" if map.len() == 4 || (map.len() == 5 && map.contains_key("record_fields")) => {
            return decoded_datum(&map, workspace, work).await.map(Value::Datum);
        }
        "array" if map.len() == 3 || (map.len() == 4 && map.contains_key("element_type_oid")) => {
            if let Some(array) = decoded_array(&mut map, workspace, work).await? {
                return Ok(Value::Array(array));
            }
        }
        "int2vector" | "oidvector" if map.len() == 2 || map.len() == 3 => {
            let kind = if tag == "int2vector" {
                LegacyVectorKind::SmallInteger
            } else {
                LegacyVectorKind::Oid
            };
            if let Some(vector) = decoded_legacy_vector(&mut map, kind, workspace, work).await? {
                return Ok(Value::LegacyVector(vector));
            }
        }
        "enum" if enum_carrier_fields(&map) => {
            return decoded_enum(&map, workspace)
                .map(Value::Enum)
                .map_err(Into::into);
        }
        "row" if map.len() == 2 || (map.len() == 3 && map.contains_key("field_types")) => {
            if let Some(row) = row::decoded(&mut map, workspace, work).await? {
                return Ok(Value::Row(row));
            }
        }
        "record" if map.len() == 2 || (map.len() == 3 && map.contains_key("type_oid")) => {
            if let Some(record) = record::decoded(&mut map, workspace, work).await? {
                return Ok(Value::Record(record));
            }
        }
        _ => {}
    }
    Ok(Value::Map(map))
}

fn decoded_log_sequence_number(
    map: &BTreeMap<String, Value>,
) -> Result<crate::LogSequenceNumber, ValueRetentionError> {
    if let (2, Some(Value::Str(text))) = (map.len(), map.get("value")) {
        if let Some(position) = crate::LogSequenceNumber::parse(text) {
            return Ok(position);
        }
    }
    Err(ValueRetentionError::Malformed {
        kind: super::LOG_SEQUENCE_NUMBER_TAG,
        reason: "expected a hexadecimal log position".into(),
    })
}

fn decoded_tuple_identifier(
    map: &BTreeMap<String, Value>,
) -> Result<crate::TupleIdentifier, ValueRetentionError> {
    match (map.len(), int_field(map, "block"), int_field(map, "offset")) {
        (3, Some(block), Some(offset)) => Ok(crate::TupleIdentifier { block, offset }),
        _ => Err(ValueRetentionError::Malformed {
            kind: super::TUPLE_IDENTIFIER_TAG,
            reason: "expected an unsigned block number and item offset".into(),
        }),
    }
}

async fn decoded_datum<W: Work>(
    map: &BTreeMap<String, Value>,
    workspace: &mut Workspace<'_>,
    work: &mut W,
) -> Result<crate::DatumValue, W::Error> {
    let malformed = || ValueRetentionError::Malformed {
        kind: "datum",
        reason: "invalid type OID, byte offset or backing bytes".into(),
    };
    let type_oid = int_field::<u32>(map, "type_oid").ok_or_else(malformed)?;
    let offset = int_field::<u32>(map, "offset").ok_or_else(malformed)?;
    let Some(Value::Str(hex)) = map.get("hex") else {
        return Err(malformed().into());
    };
    let bytes = decode_hex_bytes(hex, workspace, work)
        .await?
        .ok_or_else(malformed)?;
    workspace.reserve(size_of::<Vec<u8>>() + 2 * size_of::<usize>())?;
    let datum = crate::DatumValue::new(type_oid, offset, bytes);
    let Some(fields) = map.get("record_fields") else {
        return Ok(datum);
    };
    let Value::List(fields) = fields else {
        return Err(malformed().into());
    };
    let mut decoded = workspace.vector(fields.len())?;
    for field in fields {
        workspace.checkpoint(work).await?;
        let Value::Map(field) = field else {
            return Err(malformed().into());
        };
        let Some(Value::Bool(dropped)) = field.get("dropped") else {
            return Err(malformed().into());
        };
        if field.len() != 7 {
            return Err(malformed().into());
        }
        let type_oid = int_field(field, "type_oid").ok_or_else(malformed)?;
        let Some(Value::Str(name)) = field.get("name") else {
            return Err(malformed().into());
        };
        let name = workspace.text(name, work).await?;
        let type_modifier = int_field(field, "type_modifier").ok_or_else(malformed)?;
        let collation_oid = match field.get("collation_oid") {
            Some(Value::Null) => None,
            Some(_) => Some(int_field(field, "collation_oid").ok_or_else(malformed)?),
            None => return Err(malformed().into()),
        };
        let length = int_field(field, "length").ok_or_else(malformed)?;
        let alignment = int_field(field, "alignment").ok_or_else(malformed)?;
        decoded.push(crate::RecordDatumField {
            name,
            type_oid,
            type_modifier,
            collation_oid,
            length,
            alignment,
            dropped: *dropped,
        });
    }
    workspace.reserve(size_of::<Vec<crate::RecordDatumField>>() + 2 * size_of::<usize>())?;
    Ok(datum.with_record_fields(decoded))
}

fn enum_carrier_fields(map: &BTreeMap<String, Value>) -> bool {
    (map.len() == 3 || (map.len() == 4 && map.contains_key("label_oid")))
        && map.contains_key("type_oid")
        && map.contains_key("key")
}

/// Enum carriers are recognized by their exact field set and then validated strictly; a stored label key that does not satisfy the key invariant is corruption rather than a document map.
fn decoded_enum(
    map: &BTreeMap<String, Value>,
    workspace: &mut Workspace<'_>,
) -> Result<EnumValue, ValueRetentionError> {
    let malformed = |reason: &str| ValueRetentionError::Malformed {
        kind: "enum",
        reason: reason.to_owned(),
    };
    let type_oid = match map.get("type_oid") {
        Some(Value::Int(oid)) => {
            u32::try_from(*oid).map_err(|_| malformed("type OID out of range"))?
        }
        _ => return Err(malformed("type OID is not an integer")),
    };
    let label_oid = match map.get("label_oid") {
        None | Some(Value::Null) => None,
        Some(Value::Int(oid)) => {
            Some(u32::try_from(*oid).map_err(|_| malformed("label OID out of range"))?)
        }
        _ => return Err(malformed("label OID is not an integer")),
    };
    let Some(Value::Str(hex)) = map.get("key") else {
        return Err(malformed("label key is not hexadecimal text"));
    };
    if hex.len() / 2 > crate::MAX_ENUM_LABEL_KEY_BYTES {
        return Err(malformed("label key exceeds its length limit"));
    }
    workspace.reserve(EnumValue::retained_header_bytes() + hex.len() / 2)?;
    let key = EnumLabelKey::from_hex(hex).map_err(|error| malformed(&error.to_string()))?;
    Ok(EnumValue::new(type_oid, key).with_label_oid(label_oid))
}

async fn decoded_legacy_vector<W: Work>(
    map: &mut BTreeMap<String, Value>,
    kind: LegacyVectorKind,
    workspace: &mut Workspace<'_>,
    work: &mut W,
) -> Result<Option<LegacyVectorValue>, W::Error> {
    let Some(Value::List(values)) = map.get("values") else {
        return Ok(None);
    };
    for value in values {
        workspace.checkpoint(work).await?;
        if !kind.accepts(value) {
            return Ok(None);
        }
    }
    if map.contains_key("lower_bounds") {
        let Some(Value::List(bounds)) = map.get("lower_bounds") else {
            return Ok(None);
        };
        if bounds.len() > 1 {
            return Ok(None);
        }
        return Ok(decoded_array(map, workspace, work)
            .await?
            .map(|array| LegacyVectorValue::from_validated_array(kind, array)));
    }
    if map.len() != 2 {
        return Ok(None);
    }
    let mut dimensions = workspace.vector(1)?;
    dimensions.push(values.len());
    let mut bounds = workspace.vector(1)?;
    bounds.push(0);
    workspace.reserve(ArrayValue::decoded_header_bytes())?;
    let array = ArrayValue::from_decoded_parts(take_list(map, "values"), dimensions, bounds);
    Ok(Some(LegacyVectorValue::from_validated_array(kind, array)))
}

async fn decoded_array<W: Work>(
    map: &mut BTreeMap<String, Value>,
    workspace: &mut Workspace<'_>,
    work: &mut W,
) -> Result<Option<ArrayValue>, W::Error> {
    let element_type_oid = match map.get("element_type_oid") {
        None | Some(Value::Null) => None,
        Some(Value::Int(oid)) => match u32::try_from(*oid) {
            Ok(oid) => Some(oid),
            Err(_) => return Ok(None),
        },
        _ => return Ok(None),
    };
    let (Some(Value::List(bounds)), Some(Value::List(values))) =
        (map.get("lower_bounds"), map.get("values"))
    else {
        return Ok(None);
    };
    for bound in bounds {
        workspace.checkpoint(work).await?;
        if !matches!(bound, Value::Int(value) if i32::try_from(*value).is_ok()) {
            return Ok(None);
        }
    }
    let Some(dimensions) = workspace.shape(values, bounds.len(), work).await? else {
        return Ok(None);
    };
    if dimensions.len() != bounds.len() {
        return Ok(None);
    }
    let mut decoded_bounds = workspace.vector(bounds.len())?;
    for bound in bounds {
        workspace.checkpoint(work).await?;
        let Value::Int(bound) = bound else {
            unreachable!("array lower bound was validated");
        };
        decoded_bounds.push(i32::try_from(*bound).expect("validated lower bound"));
    }
    workspace.reserve(ArrayValue::decoded_header_bytes())?;
    let mut values = take_list(map, "values");
    workspace
        .normalize(&mut values, dimensions.len(), work)
        .await?;
    Ok(Some(
        ArrayValue::from_copied_parts(values, dimensions, decoded_bounds)
            .with_element_type_oid(element_type_oid),
    ))
}

fn take_list(map: &mut BTreeMap<String, Value>, key: &str) -> Vec<Value> {
    let Some(Value::List(values)) = map.remove(key) else {
        unreachable!("list tag was validated");
    };
    values
}

async fn decode_hex_bytes<W: Work>(
    hex: &str,
    workspace: &mut Workspace<'_>,
    work: &mut W,
) -> Result<Option<Vec<u8>>, W::Error> {
    fn nibble(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    let encoded = hex.as_bytes();
    if !encoded.len().is_multiple_of(2) {
        return Ok(None);
    }
    for chunk in encoded.chunks(4096) {
        workspace.checkpoint(work).await?;
        if chunk.iter().any(|byte| nibble(*byte).is_none()) {
            return Ok(None);
        }
    }
    let mut bytes = workspace.vector(encoded.len() / 2)?;
    for (index, pair) in encoded.as_chunks::<2>().0.iter().enumerate() {
        if index.is_multiple_of(4096) {
            workspace.checkpoint(work).await?;
        }
        let high = nibble(pair[0]).expect("validated hexadecimal digit");
        let low = nibble(pair[1]).expect("validated hexadecimal digit");
        bytes.push((high << 4) | low);
    }
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod controlled_tests;

#[cfg(test)]
mod enum_tests;
