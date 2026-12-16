//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Dynamic document values, serialization, and cross-numeric ordering.

use super::{
    jsonb::compare_jsonb_text, ArrayValue, BTreeMap, BitStringValue, DatumValue, DecimalValue,
    Deserialize, Deserializer, EnumValue, LegacyVectorValue, RecordValue, RowValue, Serialize,
    Serializer, TemporalValue,
};

pub(super) mod comparison_control;
pub use comparison_control::{
    compare_bytes as compare_bytes_with_control, fixed_char_comparison_text_with_control,
};
mod cloning;
mod copying;
pub use copying::ValueCopyWork;
mod decoding;
mod identity;
pub mod image;
mod nonfinite;
mod observation;
mod ownership;
pub use ownership::{OwnedValue, ValueRetirement};
mod retention;
mod serialization;
pub use decoding::JsonValueDecoder;
pub use serialization::ValueSerialization;
mod tagged;
pub use retention::ValueRetentionError;
use tagged::value_from_tagged_map;

/// Dynamic value type for document fields and posting payload extras.
///
/// Covers the JSON-like values the engine round-trips through a posting
/// list. Date and datetime variants land with the SQL type system.
#[derive(Debug, Default)]
pub enum Value {
    #[default]
    Null,
    /// Non-null zero-width value of `PostgreSQL`'s `void` pseudo-type.
    Void,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    /// A `PostgreSQL` blank-padded `CHARACTER(n)` value. The stored string
    /// includes its physical trailing spaces; SQL comparisons ignore them.
    FixedChar(String),
    Bytes(Vec<u8>),
    Temporal(TemporalValue),
    Decimal(DecimalValue),
    /// Validated `PostgreSQL` `json` text. Unlike `jsonb`, the original
    /// whitespace and object-key order are preserved.
    Json(String),
    /// Canonical `PostgreSQL` `jsonb` text. Keeping a distinct carrier
    /// preserves JSON scalars and arrays across SQL, storage, and bindings.
    JsonB(String),
    /// SQL array value with `PostgreSQL` dimension lower bounds.
    Array(ArrayValue),
    /// Atomic `int2vector` or `oidvector` with a zero-based array view.
    LegacyVector(LegacyVectorValue),
    /// Internal generic sequence carrier for vectors, tensors, JSON arrays,
    /// graph lists, and callback payloads. SQL arrays use [`Value::Array`].
    List(Vec<Value>),
    /// Anonymous `ROW(...)` constructor. This stays distinct from arrays so
    /// row comparisons retain SQL three-valued NULL semantics.
    Row(RowValue),
    /// Named composite/record value in physical field order.
    Record(RecordValue),
    /// JSON/document object value. This is not a SQL composite record.
    Map(BTreeMap<String, Value>),
    /// Label of a user-defined enum type. The immutable label key orders
    /// values in declaration order; label text is resolved from the catalog.
    Enum(EnumValue),
    /// A retained SQL field that has not been physically interpreted. SQL must read it before value-based operations; NULL tests and type inspection do not read its bytes.
    Datum(DatumValue),
    /// A validated host value. Core compares only its representation. SQL
    /// selection, output and persistence require a bound type contract.
    Extension(crate::extensions::ExtensionValue),
    /// A finite packed bit sequence. SQL's declaration descriptor distinguishes fixed and varying length constraints.
    BitString(BitStringValue),
    /// A SQL tuple identifier with unsigned block and offset components.
    TupleIdentifier(crate::TupleIdentifier),
    /// A log position with unsigned ordering and two hexadecimal words on output.
    LogSequenceNumber(crate::LogSequenceNumber),
}

impl Value {
    /// Borrow SQL array metadata, including a legacy vector's own zero-based dimension. Array construction and row-major traversal still treat a legacy vector as one atomic element.
    pub fn array_view(&self) -> Option<&ArrayValue> {
        match self {
            Self::Array(array) => Some(array),
            Self::LegacyVector(vector) => Some(vector.as_array()),
            _ => None,
        }
    }
}

#[derive(Serialize)]
struct TaggedText<'a> {
    #[serde(rename = "$uqa_type")]
    kind: &'static str,
    value: &'a str,
}

#[derive(Serialize)]
struct TaggedUnit {
    #[serde(rename = "$uqa_type")]
    kind: &'static str,
}

#[derive(Serialize)]
struct TaggedBytes<'a> {
    #[serde(rename = "$uqa_type")]
    kind: &'static str,
    hex: &'a str,
}

const LOG_SEQUENCE_NUMBER_TAG: &str = "pg_lsn";
const TUPLE_IDENTIFIER_TAG: &str = "tuple_identifier";

#[derive(Serialize)]
struct TaggedTupleIdentifier {
    #[serde(rename = "$uqa_type")]
    kind: &'static str,
    block: u32,
    offset: u16,
}

#[derive(Serialize)]
struct TaggedBitString<'a> {
    #[serde(rename = "$uqa_type")]
    kind: &'static str,
    bit_len: u32,
    hex: &'a str,
}

#[derive(Serialize)]
struct TaggedArray<'a> {
    #[serde(rename = "$uqa_type")]
    kind: &'static str,
    lower_bounds: &'a [i32],
    values: &'a [Value],
    #[serde(skip_serializing_if = "Option::is_none")]
    element_type_oid: Option<u32>,
}

#[derive(Serialize)]
struct TaggedEnum<'a> {
    #[serde(rename = "$uqa_type")]
    kind: &'static str,
    type_oid: u32,
    key: &'a super::EnumLabelKey,
    #[serde(skip_serializing_if = "Option::is_none")]
    label_oid: Option<u32>,
}

#[derive(Serialize)]
struct TaggedDatum<'a> {
    #[serde(rename = "$uqa_type")]
    kind: &'static str,
    type_oid: u32,
    offset: u32,
    hex: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    record_fields: Option<&'a [crate::RecordDatumField]>,
}

impl Serialize for Value {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Null => serializer.serialize_unit(),
            Self::Void => TaggedUnit { kind: "void" }.serialize(serializer),
            Self::Bool(value) => serializer.serialize_bool(*value),
            Self::Int(value) => serializer.serialize_i64(*value),
            Self::LogSequenceNumber(value) => TaggedText {
                kind: LOG_SEQUENCE_NUMBER_TAG,
                value: &value.to_string(),
            }
            .serialize(serializer),
            Self::TupleIdentifier(value) => TaggedTupleIdentifier {
                kind: TUPLE_IDENTIFIER_TAG,
                block: value.block,
                offset: value.offset,
            }
            .serialize(serializer),
            Self::Float(value) => nonfinite::serialize(*value, serializer),
            Self::Str(value) => serializer.serialize_str(value),
            Self::FixedChar(value) => TaggedText {
                kind: "fixed_char",
                value,
            }
            .serialize(serializer),
            Self::Bytes(value) => TaggedBytes {
                kind: "bytes",
                hex: &hex_text::<S::Error>(value)?,
            }
            .serialize(serializer),
            Self::BitString(value) => TaggedBitString {
                kind: "bit_string",
                bit_len: value.bit_len(),
                hex: &hex_text::<S::Error>(value.as_bytes())?,
            }
            .serialize(serializer),
            Self::Temporal(value) => value.serialize(serializer),
            Self::Decimal(value) => value.serialize(serializer),
            Self::Json(value) | Self::JsonB(value) => TaggedText {
                kind: if matches!(self, Self::Json(_)) {
                    "json"
                } else {
                    "jsonb"
                },
                value,
            }
            .serialize(serializer),
            Self::Array(value) => TaggedArray {
                kind: "array",
                lower_bounds: value.lower_bounds(),
                values: value.elements(),
                element_type_oid: value.element_type_oid(),
            }
            .serialize(serializer),
            Self::LegacyVector(value) => value.serialize(serializer),
            Self::List(value) => value.serialize(serializer),
            Self::Row(values) => values.serialize(serializer),
            Self::Record(fields) => fields.serialize(serializer),
            Self::Extension(_) => Err(serde::ser::Error::custom(
                "extension value requires its storage contract",
            )),
            Self::Datum(value) => TaggedDatum {
                kind: "datum",
                type_oid: value.type_oid(),
                offset: value.offset(),
                hex: &hex_text::<S::Error>(value.bytes())?,
                record_fields: value.record_fields(),
            }
            .serialize(serializer),
            Self::Map(value) => value.serialize(serializer),
            Self::Enum(value) => TaggedEnum {
                kind: "enum",
                type_oid: value.type_oid(),
                key: value.key(),
                label_oid: value.label_oid(),
            }
            .serialize(serializer),
        }
    }
}

/// Lowercase hexadecimal text with fallible allocation for serialized byte payloads.
fn hex_text<E: serde::ser::Error>(bytes: &[u8]) -> std::result::Result<String, E> {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";

    let capacity = bytes
        .len()
        .checked_mul(2)
        .ok_or_else(|| E::custom("byte value hex representation exceeds the addressable range"))?;
    let mut hex = String::new();
    hex.try_reserve_exact(capacity).map_err(|error| {
        E::custom(format!(
            "cannot allocate byte value hex representation: {error}"
        ))
    })?;
    for byte in bytes {
        hex.push(char::from(DIGITS[usize::from(byte >> 4)]));
        hex.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    Ok(hex)
}

/// Hand-written [`Deserialize`] for scalar JSON values, explicit tagged
/// byte/temporal/decimal values, ordinary arrays, and maps, without the untagged
/// machinery's per-variant trial errors. Untagged deserialization
/// buffers the input and formats a rejection error for every variant
/// that does not match; profiling showed that error construction alone
/// consuming a quarter of `SQLite` read time. The visitor dispatches on
/// the self-describing input directly instead.
struct ValueVisitor;

impl<'de> serde::de::Visitor<'de> for ValueVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("a UQA value")
    }

    fn visit_unit<E>(self) -> std::result::Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E>(self) -> std::result::Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D>(self, deserializer: D) -> std::result::Result<Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        Value::deserialize(deserializer)
    }

    fn visit_bool<E>(self, value: bool) -> std::result::Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> std::result::Result<Value, E> {
        Ok(Value::Int(value))
    }

    fn visit_u64<E>(self, value: u64) -> std::result::Result<Value, E> {
        // The untagged order tries Int(i64) before Float, so
        // only out-of-range magnitudes land on Float.
        Ok(i64::try_from(value).map_or(Value::Float(value as f64), Value::Int))
    }

    fn visit_f64<E>(self, value: f64) -> std::result::Result<Value, E> {
        Ok(Value::Float(value))
    }

    fn visit_str<E>(self, value: &str) -> std::result::Result<Value, E> {
        Ok(Value::Str(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> std::result::Result<Value, E> {
        Ok(Value::Str(value))
    }

    fn visit_bytes<E>(self, value: &[u8]) -> std::result::Result<Value, E> {
        Ok(Value::Bytes(value.to_vec()))
    }

    fn visit_byte_buf<E>(self, value: Vec<u8>) -> std::result::Result<Value, E> {
        Ok(Value::Bytes(value))
    }

    fn visit_seq<A>(self, mut access: A) -> std::result::Result<Value, A::Error>
    where
        A: serde::de::SeqAccess<'de>,
    {
        // `SeqAccess::size_hint` is supplied by the input decoder and
        // is not trustworthy enough to hand directly to an infallible
        // allocation. Reserve a bounded useful prefix, then make every
        // subsequent growth fallible as elements actually arrive.
        let initial = access.size_hint().unwrap_or(0).min(4_096);
        let mut items: Vec<Value> = Vec::new();
        items.try_reserve_exact(initial).map_err(|error| {
            <A::Error as serde::de::Error>::custom(format!(
                "cannot allocate UQA value sequence: {error}"
            ))
        })?;
        while let Some(item) = access.next_element::<Value>()? {
            if items.len() == items.capacity() {
                items.try_reserve(1).map_err(|error| {
                    <A::Error as serde::de::Error>::custom(format!(
                        "cannot grow UQA value sequence: {error}"
                    ))
                })?;
            }
            items.push(item);
        }
        Ok(Value::List(items))
    }

    fn visit_map<A>(self, mut access: A) -> std::result::Result<Value, A::Error>
    where
        A: serde::de::MapAccess<'de>,
    {
        let mut map = BTreeMap::new();
        while let Some((key, value)) = access.next_entry::<String, Value>()? {
            map.insert(key, value);
        }
        if map.len() == 1 {
            if let Some(Value::Str(number)) =
                map.get(crate::json::JsonScalarProtocol::installed().number)
            {
                if let Some(value) = decoding::primitive_number(number) {
                    return Ok(value);
                }
                if let Some(decimal) = DecimalValue::parse(number) {
                    return Ok(Value::Decimal(decimal));
                }
                return Err(<A::Error as serde::de::Error>::custom(
                    "invalid arbitrary-precision JSON number",
                ));
            }
        }
        value_from_tagged_map(map).map_err(<A::Error as serde::de::Error>::custom)
    }
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(ValueVisitor)
    }
}

fn compare_floats(left: f64, right: f64) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    if left == right {
        return Ordering::Equal;
    }
    if left.is_nan() {
        return if right.is_nan() {
            Ordering::Equal
        } else {
            Ordering::Greater
        };
    }
    if right.is_nan() || left < right {
        Ordering::Less
    } else {
        Ordering::Greater
    }
}

fn compare_integer_float(integer: i64, float: f64) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    const I64_UPPER_EXCLUSIVE: f64 = 9_223_372_036_854_775_808.0;
    const I64_LOWER_INCLUSIVE: f64 = -9_223_372_036_854_775_808.0;

    if float.is_nan() || float >= I64_UPPER_EXCLUSIVE {
        return Ordering::Less;
    }
    if float < I64_LOWER_INCLUSIVE {
        return Ordering::Greater;
    }
    let truncated = float.trunc() as i64;
    match integer.cmp(&truncated) {
        Ordering::Equal if float > truncated as f64 => Ordering::Less,
        Ordering::Equal if float < truncated as f64 => Ordering::Greater,
        ordering => ordering,
    }
}

fn compare_float_decimal(float: f64, decimal: &DecimalValue) -> std::cmp::Ordering {
    DecimalValue::from_f64_exact(float).cmp(decimal)
}

fn compare_postgres_container_values(left: &[Value], right: &[Value]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    for (left, right) in left.iter().zip(right) {
        let ordering = match (left, right) {
            (Value::Null, Value::Null) => Ordering::Equal,
            (Value::Null, _) => Ordering::Greater,
            (_, Value::Null) => Ordering::Less,
            _ => left.cmp(right),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    left.len().cmp(&right.len())
}

pub(super) fn compare_postgres_arrays(left: &ArrayValue, right: &ArrayValue) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let mut left_values = left.flattened_elements();
    let mut right_values = right.flattened_elements();
    loop {
        let ordering = match (left_values.next(), right_values.next()) {
            (Some(Value::Null), Some(Value::Null)) => Ordering::Equal,
            (Some(Value::Null), Some(_)) | (Some(_), None) => Ordering::Greater,
            (Some(_), Some(Value::Null)) | (None, Some(_)) => Ordering::Less,
            (Some(left), Some(right)) => left.cmp(right),
            (None, None) => break,
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    left.dimensions()
        .len()
        .cmp(&right.dimensions().len())
        .then_with(|| left.dimensions().cmp(right.dimensions()))
        .then_with(|| left.lower_bounds().cmp(right.lower_bounds()))
}

// `Value` carries `f64`, so equality and ordering are implemented together.
// NaN compares equal to NaN and greater than finite values, signed zeroes are
// equal, and cross-numeric variants use numeric rather than discriminant order.
// PostgreSQL's B-tree ordering for array/composite fields considers NULL equal
// to NULL and greater than a non-NULL field. This keeps `Eq`/`Ord` consistent
// for BTree keys used by joins, DISTINCT, array_sort, and MIN/MAX.
impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for Value {}

impl PartialOrd for Value {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Value {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, other) {
            (Value::Null, Value::Null) | (Value::Void, Value::Void) => Ordering::Equal,
            (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
            (Value::Int(a), Value::Int(b)) => a.cmp(b),
            (Value::Float(a), Value::Float(b)) => compare_floats(*a, *b),
            (Value::Decimal(a), Value::Decimal(b)) => a.cmp(b),
            // Internal numeric keys compare exact represented values. SQL operator selection owns any required operand coercions.
            (Value::Int(a), Value::Float(b)) => compare_integer_float(*a, *b),
            (Value::Float(a), Value::Int(b)) => compare_integer_float(*b, *a).reverse(),
            (Value::Int(a), Value::Decimal(b)) => DecimalValue::from_i64(*a).cmp(b),
            (Value::Decimal(a), Value::Int(b)) => a.cmp(&DecimalValue::from_i64(*b)),
            (Value::Float(a), Value::Decimal(b)) => compare_float_decimal(*a, b),
            (Value::Decimal(a), Value::Float(b)) => compare_float_decimal(*b, a).reverse(),
            (Value::Bool(a), Value::Int(b)) => i64::from(*a).cmp(b),
            (Value::Int(a), Value::Bool(b)) => a.cmp(&i64::from(*b)),
            (Value::Bool(a), Value::Float(b)) => compare_integer_float(i64::from(*a), *b),
            (Value::Float(a), Value::Bool(b)) => compare_integer_float(i64::from(*b), *a).reverse(),
            (Value::Bool(a), Value::Decimal(b)) => DecimalValue::from_bool(*a).cmp(b),
            (Value::Decimal(a), Value::Bool(b)) => a.cmp(&DecimalValue::from_bool(*b)),
            (Value::Str(a), Value::Str(b)) | (Value::Json(a), Value::Json(b)) => a.cmp(b),
            (Value::JsonB(a), Value::JsonB(b)) => compare_jsonb_text(a, b),
            (Value::FixedChar(a), Value::FixedChar(b)) => {
                fixed_char_text(a).cmp(fixed_char_text(b))
            }
            (Value::Bytes(a), Value::Bytes(b)) => a.cmp(b),
            (Value::BitString(a), Value::BitString(b)) => a.cmp(b),
            (Value::TupleIdentifier(a), Value::TupleIdentifier(b)) => a.cmp(b),
            (Value::LogSequenceNumber(a), Value::LogSequenceNumber(b)) => a.cmp(b),
            (Value::Temporal(a), Value::Temporal(b)) => a.cmp(b),
            (Value::Array(a), Value::Array(b)) => compare_postgres_arrays(a, b),
            (Value::LegacyVector(a), Value::LegacyVector(b)) => a.cmp(b),
            (Value::List(a), Value::List(b)) => compare_postgres_container_values(a, b),
            (Value::Row(a), Value::Row(b)) => compare_postgres_container_values(a, b),
            (Value::Record(a), Value::Record(b)) => compare_postgres_record_values(a, b),
            (Value::Map(a), Value::Map(b)) => a.cmp(b),
            (Value::Enum(a), Value::Enum(b)) => a.cmp(b),
            (Value::Extension(a), Value::Extension(b)) => a.representation_cmp(b),
            (Value::Datum(a), Value::Datum(b)) => a.cmp(b),
            _ => discriminant(self).cmp(&discriminant(other)),
        }
    }
}

fn discriminant(v: &Value) -> u8 {
    match v {
        Value::Null => 0,
        Value::Void => 1,
        Value::Bool(_) | Value::Int(_) | Value::Float(_) | Value::Decimal(_) => 2,
        Value::Str(_) => 3,
        Value::FixedChar(_) => 4,
        Value::Bytes(_) => 5,
        Value::Temporal(_) => 6,
        Value::Json(_) => 7,
        Value::JsonB(_) => 8,
        Value::Array(_) => 9,
        Value::List(_) => 10,
        Value::Row(_) => 11,
        Value::Record(_) => 12,
        Value::Map(_) => 13,
        Value::LegacyVector(_) => 14,
        Value::Enum(_) => 15,
        Value::Datum(_) => 16,
        Value::BitString(_) => 17,
        Value::TupleIdentifier(_) => 18,
        Value::LogSequenceNumber(_) => 19,
        Value::Extension(_) => 20,
    }
}

fn compare_postgres_record_values(
    left: &crate::RecordValue,
    right: &crate::RecordValue,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    for ((_, left), (_, right)) in left.iter().zip(right) {
        let ordering = match (left, right) {
            (Value::Null, Value::Null) => Ordering::Equal,
            (Value::Null, _) => Ordering::Greater,
            (_, Value::Null) => Ordering::Less,
            _ => left.cmp(right),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    left.len().cmp(&right.len())
}

fn fixed_char_text(value: &str) -> &str {
    value.trim_end_matches(' ')
}
