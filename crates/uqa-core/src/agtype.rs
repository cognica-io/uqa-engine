//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Canonical Apache AGE `agtype` value model and text rendering.
//!
//! AGE renders every Cypher result as `agtype` text: JSON-like output
//! with JSONB object-key ordering (shorter keys first, ties bytewise),
//! `::vertex` / `::edge` / `::path` suffixes on graph entities,
//! `PostgreSQL` `float8out` shortest-round-trip float formatting (plus
//! a trailing `.0` when the output would otherwise look integral), and
//! `", "` / `": "` separators. This module reproduces that rendering
//! byte-for-byte against AGE 1.6.0 and defines the total ordering
//! `agtype` uses for `ORDER BY` and comparison operators:
//! path < edge < vertex < object < list < string < bool < number < null.
//!
//! Graph entities travel through the Cypher pipeline as tagged
//! [`Value::Map`] envelopes (see [`AGTYPE_KIND_KEY`]) so vertices,
//! edges, and paths survive `WITH` projections, `collect(...)`, and
//! map/list nesting without a dedicated enum variant in `uqa_core`.

pub mod arithmetic;
mod casts;
pub mod graphid;
pub use casts::{decode_text, decode_with_control, AGEConversionError, Typecast};

/// Read a bound SQL agtype value in either its stored or projected representation.
pub fn rendered(value: &Value) -> Option<&str> {
    match value {
        Value::Str(text) | Value::JsonB(text) => Some(text),
        _ => None,
    }
}

/// SQL representation produced by a Cypher expression before conversion
/// to a column in the caller's record definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CypherResultType {
    AGType,
    GraphID,
    Vertex,
    Edge,
    Boolean,
    Int2,
    Int4,
    Int8,
    Float8,
    Text,
    JSON,
    JSONB,
}

impl CypherResultType {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::AGType => "agtype",
            Self::GraphID => "graphid",
            Self::Vertex => KIND_VERTEX,
            Self::Edge => KIND_EDGE,
            Self::Boolean => "boolean",
            Self::Int2 => "smallint",
            Self::Int4 => "integer",
            Self::Int8 => "bigint",
            Self::Float8 => "double precision",
            Self::Text => "text",
            Self::JSON => "json",
            Self::JSONB => "jsonb",
        }
    }
}

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::{
    memory::{ProductionControl, ProductionString, ProductionVec},
    Edge, Value, ValueRetentionError, Vertex,
};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgtypeConversionError {
    #[error("graph id {id} cannot be represented as an agtype integer")]
    GraphIdOutOfRange { id: u64 },
}

/// AGE exposes the same 64 bits as a signed agtype integer.
pub fn graph_id(id: u64) -> Result<i64, AgtypeConversionError> {
    Ok(id.cast_signed())
}

/// Convert an edge's ID and endpoints in agtype field order.
pub fn edge_ids(edge: &Edge) -> Result<[i64; 3], AgtypeConversionError> {
    Ok([
        graph_id(edge.edge_id)?,
        graph_id(edge.source_id)?,
        graph_id(edge.target_id)?,
    ])
}

/// Reserved map key that tags a [`Value::Map`] as a graph-entity
/// envelope. The key cannot be produced by Cypher map literals (map
/// keys are identifiers or quoted names without `@` in this dialect).
pub const AGTYPE_KIND_KEY: &str = "@agtype";

const KIND_VERTEX: &str = "vertex";
const KIND_EDGE: &str = "edge";
const KIND_PATH: &str = "path";
const ID: &str = "id";
const LABEL: &str = "label";
const PROPERTIES: &str = "properties";
const END_ID: &str = "end_id";
const START_ID: &str = "start_id";
const ELEMENTS: &str = "elements";
pub(crate) const NUMERIC: &str = "numeric";

/// SQL values retain the AGE text representation across intermediate rows and spill files. Recover the typed operands for the same order used by Cypher.
pub fn compare_sql(
    left: &Value,
    right: &Value,
    control: &crate::memory::ProductionControl<'_>,
) -> Result<Ordering, crate::json::JSONReadError> {
    control.with_value_decoder(|decoder| {
        let a = rendered(left).map(|s| decoder.agtype(s)).transpose()?;
        let b = rendered(right).map(|s| decoder.agtype(s)).transpose()?;
        let order = cmp(a.as_deref().unwrap_or(left), b.as_deref().unwrap_or(right));
        control.check_cancellation()?;
        Ok(order)
    })
}

/// Entity kind carried by an agtype envelope map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityKind {
    Vertex,
    Edge,
    Path,
}

/// Wrap a [`Vertex`] into its agtype envelope value.
pub fn vertex_to_value(vertex: &Vertex) -> Result<Value, AgtypeConversionError> {
    let mut map = BTreeMap::new();
    map.insert(AGTYPE_KIND_KEY.into(), Value::Str(KIND_VERTEX.into()));
    map.insert(ID.into(), Value::Int(graph_id(vertex.vertex_id)?));
    map.insert(LABEL.into(), Value::Str(vertex.label.clone()));
    map.insert(PROPERTIES.into(), Value::Map(vertex.properties.clone()));
    Ok(Value::Map(map))
}

/// Wrap an [`Edge`] into its agtype envelope value.
pub fn edge_to_value(edge: &Edge) -> Result<Value, AgtypeConversionError> {
    let [id, start, end] = edge_ids(edge)?;
    let mut map = BTreeMap::new();
    map.insert(AGTYPE_KIND_KEY.into(), Value::Str(KIND_EDGE.into()));
    map.insert(ID.into(), Value::Int(id));
    map.insert(LABEL.into(), Value::Str(edge.label.clone()));
    map.insert(START_ID.into(), Value::Int(start));
    map.insert(END_ID.into(), Value::Int(end));
    map.insert(PROPERTIES.into(), Value::Map(edge.properties.clone()));
    Ok(Value::Map(map))
}

/// Wrap an ordered vertex/edge element sequence into a path envelope.
/// Elements must already be vertex / edge envelopes.
pub fn path_to_value(elements: Vec<Value>) -> Value {
    let mut map = BTreeMap::new();
    map.insert(AGTYPE_KIND_KEY.into(), Value::Str(KIND_PATH.into()));
    map.insert(EntityField::Elements.name().into(), Value::List(elements));
    Value::Map(map)
}

/// Entity kind of an envelope value, or `None` for plain values.
pub fn entity_kind(value: &Value) -> Option<EntityKind> {
    let Value::Map(map) = value else {
        return None;
    };
    match map.get(AGTYPE_KIND_KEY) {
        Some(Value::Str(kind)) if kind == KIND_VERTEX => Some(EntityKind::Vertex),
        Some(Value::Str(kind)) if kind == KIND_EDGE => Some(EntityKind::Edge),
        Some(Value::Str(kind)) if kind == KIND_PATH => Some(EntityKind::Path),
        _ => None,
    }
}

/// Graph id of a vertex / edge envelope.
pub fn entity_id(value: &Value) -> Option<i64> {
    match (entity_kind(value)?, value) {
        (EntityKind::Vertex | EntityKind::Edge, Value::Map(map)) => match map.get(ID) {
            Some(Value::Int(id)) => Some(*id),
            _ => None,
        },
        _ => None,
    }
}

/// Label of a vertex / edge envelope.
pub fn entity_label(value: &Value) -> Option<&str> {
    match (entity_kind(value)?, value) {
        (EntityKind::Vertex | EntityKind::Edge, Value::Map(map)) => match map.get(LABEL) {
            Some(Value::Str(label)) => Some(label),
            _ => None,
        },
        _ => None,
    }
}

/// Property map of a vertex / edge envelope.
pub fn entity_properties(value: &Value) -> Option<&BTreeMap<String, Value>> {
    match (entity_kind(value)?, value) {
        (EntityKind::Vertex | EntityKind::Edge, Value::Map(map)) => match map.get(PROPERTIES) {
            Some(Value::Map(props)) => Some(props),
            _ => None,
        },
        _ => None,
    }
}

/// `start_id` of an edge envelope.
pub fn edge_start_id(value: &Value) -> Option<i64> {
    match (entity_kind(value)?, value) {
        (EntityKind::Edge, Value::Map(map)) => match map.get(START_ID) {
            Some(Value::Int(id)) => Some(*id),
            _ => None,
        },
        _ => None,
    }
}

/// `end_id` of an edge envelope.
pub fn edge_end_id(value: &Value) -> Option<i64> {
    match (entity_kind(value)?, value) {
        (EntityKind::Edge, Value::Map(map)) => match map.get(END_ID) {
            Some(Value::Int(id)) => Some(*id),
            _ => None,
        },
        _ => None,
    }
}

/// Ordered elements of a path envelope.
pub fn path_elements(value: &Value) -> Option<&[Value]> {
    match (entity_kind(value)?, value) {
        (EntityKind::Path, Value::Map(map)) => match map.get(EntityField::Elements.name()) {
            Some(Value::List(elements)) => Some(elements),
            _ => None,
        },
        _ => None,
    }
}

/// AGE `agtype_value_type` enum ordinal, used verbatim inside AGE
/// error messages such as `abs() unsupported argument agtype 1`.
pub fn agtype_type_ordinal(value: &Value) -> u8 {
    match entity_kind(value) {
        Some(EntityKind::Vertex) => 6,
        Some(EntityKind::Edge) => 7,
        Some(EntityKind::Path) => 8,
        None => match value {
            Value::Null => 0,
            Value::Void
            | Value::Str(_)
            | Value::FixedChar(_)
            | Value::TupleIdentifier(_)
            | Value::LogSequenceNumber(_) => 1,
            Value::Decimal(_) => 2,
            Value::Int(_) => 3,
            Value::Float(_) => 4,
            Value::Bool(_) => 5,
            Value::Array(_) | Value::LegacyVector(_) | Value::List(_) | Value::Row(_) => 9,
            Value::Record(_) | Value::Map(_) | Value::Extension(_) | Value::Enum(_) => 10,
            Value::Json(text) | Value::JsonB(text) => json_type_ordinal(text),
            Value::Bytes(_) | Value::Temporal(_) | Value::Datum(_) | Value::BitString(_) => 11,
        },
    }
}

/// Human-readable agtype type name used in cast error messages
/// (`cannot cast agtype integer to type boolean`).
pub fn agtype_type_name(value: &Value) -> &'static str {
    match entity_kind(value) {
        Some(kind) => kind.name(),
        None => match value {
            Value::Null => "null",
            Value::Void
            | Value::Str(_)
            | Value::FixedChar(_)
            | Value::TupleIdentifier(_)
            | Value::LogSequenceNumber(_) => "string",
            Value::Bool(_) => "boolean",
            Value::Int(_) => "integer",
            Value::Float(_) => "float",
            Value::Decimal(_) => NUMERIC,
            Value::Array(_) | Value::LegacyVector(_) | Value::List(_) | Value::Row(_) => "list",
            Value::Record(_) | Value::Map(_) | Value::Extension(_) | Value::Enum(_) => "map",
            Value::Json(text) | Value::JsonB(text) => json_type_name(text),
            Value::Bytes(_) => "bytea",
            Value::Temporal(_) => "temporal",
            Value::Datum(_) => "datum",
            Value::BitString(_) => "bit string",
        },
    }
}

// ---------------------------------------------------------------------
// Float formatting
// ---------------------------------------------------------------------

pub use crate::format_float_pg;

/// agtype float rendering: `float8out` plus a trailing `.0` when the
/// output has no `.` / exponent / special marker, so floats stay
/// visually distinct from integers (`100.0`, `-0.0`, `1e+15`, `NaN`).
pub fn format_float_agtype(f: f64) -> String {
    let text = format_float_pg(f);
    if text.bytes().any(|b| matches!(b, b'.' | b'e' | b'N' | b'I')) {
        text
    } else {
        format!("{text}.0")
    }
}

// ---------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------

/// Canonical agtype text of a value. Top-level SQL NULL handling is
/// the caller's concern; a bare `Value::Null` renders as `null` (the
/// in-container spelling).
pub fn render(value: &Value) -> String {
    Format::AGType.render(value)
}

/// Sort borrowed fields in AGE order. A later field replaces an earlier field
/// with the same key. The sort uses only the admitted slot array.
pub fn render_object_into<'k, T: Copy, E: From<ValueRetentionError>>(
    fields: impl ExactSizeIterator<Item = (&'k str, T)>,
    out: &mut ProductionString<'_>,
    mut field: impl FnMut(T, &mut ProductionString<'_>) -> Result<(), E>,
) -> Result<(), E> {
    let mut entries = ProductionVec::new(out.control());
    entries.reserve(fields.len())?;
    for (i, (key, value)) in fields.enumerate() {
        entries.push_copy((key, i, value))?;
    }
    let control = out.control();
    crate::ordering::sort_by_with_control(
        entries.as_mut_slice(),
        &mut || control.check(),
        |a, b, _| {
            let order = match a.0.len().cmp(&b.0.len()) {
                Ordering::Equal => {
                    crate::compare_bytes_with_control(a.0.as_bytes(), b.0.as_bytes(), &control)?
                }
                order => order,
            };
            Ok(order.then_with(|| a.1.cmp(&b.1)))
        },
    )?;
    out.push('{')?;
    let mut fields = entries.iter().peekable();
    while let Some(&(key, _, value)) = fields.next() {
        if fields.peek().is_some_and(|next| next.0 == key) {
            continue;
        }
        render_json_string(key, out)?;
        out.push_str(": ")?;
        field(value, out)?;
        if fields.peek().is_some() {
            out.push_str(", ")?;
        }
    }
    out.push('}')?;
    Ok(())
}

/// Append one agtype value to an admitted statement buffer.
pub fn render_into(
    value: &Value,
    out: &mut ProductionString<'_>,
) -> Result<(), ValueRetentionError> {
    Format::AGType.append(value, out)
}

/// Text for the SQL JSON input routine, without agtype annotations.
#[must_use]
pub fn render_json(value: &Value) -> String {
    Format::JSON.render(value)
}

/// Physical fields shared by AGE records and graph values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntityField {
    ID,
    Label,
    EndID,
    StartID,
    Properties,
    Elements,
}
impl EntityField {
    pub const fn name(self) -> &'static str {
        match self {
            Self::ID => ID,
            Self::Label => LABEL,
            Self::EndID => END_ID,
            Self::StartID => START_ID,
            Self::Properties => PROPERTIES,
            Self::Elements => ELEMENTS,
        }
    }
    pub const fn graph_id(self) -> bool {
        matches!(self, Self::ID | Self::StartID | Self::EndID)
    }
}

impl EntityKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Vertex => KIND_VERTEX,
            Self::Edge => KIND_EDGE,
            Self::Path => KIND_PATH,
        }
    }
    /// Composite column order shared by the AGE converters.
    pub const fn fields(self) -> &'static [EntityField] {
        use EntityField as Field;
        match self {
            Self::Vertex => &[Field::ID, Field::Label, Field::Properties],
            Self::Edge => &[
                Field::ID,
                Field::Label,
                Field::EndID,
                Field::StartID,
                Field::Properties,
            ],
            Self::Path => &[Field::Elements],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    AGType,
    JSON,
}

impl Format {
    fn render(self, value: &Value) -> String {
        let mut out = ProductionString::new(ProductionControl::uncontrolled());
        self.append(value, &mut out)
            .expect("uncontrolled agtype rendering");
        out.finish()
            .expect("complete output")
            .into_uncontrolled()
            .expect("ordinary output")
    }

    fn append(
        self,
        value: &Value,
        out: &mut ProductionString<'_>,
    ) -> Result<(), ValueRetentionError> {
        let Some(kind) = entity_kind(value) else {
            return self.plain(value, out);
        };
        match kind {
            EntityKind::Vertex | EntityKind::Edge => self.entity_body(value, kind.fields(), out),
            EntityKind::Path => self.sequence(path_elements(value).unwrap_or_default(), out),
        }?;
        if self == Self::AGType {
            out.push_str("::")?;
            out.push_str(agtype_type_name(value))?;
        }
        Ok(())
    }
}

/// Opaque carriers borrow their payload until each field reaches the output.
#[derive(Clone, Copy)]
enum Field<'a> {
    Text(&'a str),
    Hex(&'a [u8]),
    Number(u32),
}

fn tagged<const N: usize>(
    fields: [(&'static str, Field<'_>); N],
    out: &mut ProductionString<'_>,
) -> Result<(), ValueRetentionError> {
    render_object_into(fields.into_iter(), out, |field, out| match field {
        Field::Hex(bytes) => {
            out.push('"')?;
            out.push_hex(bytes)?;
            out.push('"')
        }
        Field::Text(text) => render_json_string(text, out),
        Field::Number(number) => out.push_str(&number.to_string()),
    })
}

impl Format {
    fn plain(
        self,
        value: &Value,
        out: &mut ProductionString<'_>,
    ) -> Result<(), ValueRetentionError> {
        match value {
            Value::Null => out.push_str("null"),
            Value::Void => render_json_string("", out),
            Value::Bool(true) => out.push_str("true"),
            Value::Bool(false) => out.push_str("false"),
            Value::Int(n) => out.push_str(&n.to_string()),
            Value::Float(f) => out.push_str(&format_float_agtype(*f)),
            Value::Decimal(d) => {
                let text = d.to_sql_string_with_control(&out.control())?;
                if d.is_nan() || d.is_infinite() {
                    return render_json_string(&text, out);
                }
                out.push_str(&text)?;
                if self == Self::AGType {
                    out.push_str("::")?;
                    out.push_str(NUMERIC)?;
                }
                Ok(())
            }
            Value::Str(s) | Value::FixedChar(s) => render_json_string(s, out),
            Value::Bytes(b) => {
                out.push_str("\"\\\\x")?;
                out.push_hex(b)?;
                out.push('"')
            }
            Value::TupleIdentifier(value) => render_json_string(&value.to_string(), out),
            Value::LogSequenceNumber(value) => render_json_string(&value.to_string(), out),
            Value::BitString(bits) => {
                render_json_string(&bits.to_sql_string_with_control(&out.control())?, out)
            }
            Value::Temporal(t) => render_json_string(
                &t.to_json_string_at_offset_with_control(0, &out.control())?,
                out,
            ),
            Value::Extension(value) => {
                let identity = value.identity();
                tagged(
                    [
                        ("$uqa_type", Field::Text("extension")),
                        ("database", Field::Hex(&identity.ty.database().as_bytes())),
                        ("object", Field::Hex(&identity.ty.object())),
                        ("format", Field::Number(identity.format.get())),
                        ("hex", Field::Hex(value.payload())),
                    ],
                    out,
                )
            }
            Value::Datum(datum) => tagged(
                [
                    ("$uqa_type", Field::Text("datum")),
                    ("type_oid", Field::Number(datum.type_oid())),
                    ("offset", Field::Number(datum.offset())),
                    ("hex", Field::Hex(datum.bytes())),
                ],
                out,
            ),
            Value::Json(text) | Value::JsonB(text) => out.push_str(text),
            Value::Array(array) => self.sequence(array.elements(), out),
            Value::LegacyVector(vector) => self.sequence(vector.elements(), out),
            Value::List(items) => self.sequence(items, out),
            Value::Row(items) => self.sequence(items.values(), out),
            Value::Record(fields) => {
                out.push('{')?;
                for (index, (name, value)) in fields.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ")?;
                    }
                    render_json_string(name, out)?;
                    out.push_str(": ")?;
                    self.append(value, out)?;
                }
                out.push('}')
            }
            Value::Map(map) => {
                render_object_into(map.iter().map(|(key, v)| (key.as_str(), v)), out, |v, o| {
                    self.append(v, o)
                })
            }
            // Label text belongs to the SQL catalog, so a raw carrier renders as its serialized tagged object rather than an invented label.
            Value::Enum(value) => tagged(
                [
                    ("$uqa_type", Field::Text("enum")),
                    ("key", Field::Hex(value.key().as_bytes())),
                    ("type_oid", Field::Number(value.type_oid())),
                ],
                out,
            ),
        }
    }

    /// Render list-shaped values as `[a, b, ...]`.
    fn sequence(
        self,
        items: &[Value],
        out: &mut ProductionString<'_>,
    ) -> Result<(), ValueRetentionError> {
        out.push('[')?;
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                out.push_str(", ")?;
            }
            self.append(item, out)?;
        }
        out.push(']')
    }

    /// Render vertex / edge envelope bodies with AGE's fixed field order
    /// (which coincides with JSONB key ordering for these field names).
    fn entity_body(
        self,
        value: &Value,
        fields: &[EntityField],
        out: &mut ProductionString<'_>,
    ) -> Result<(), ValueRetentionError> {
        let Value::Map(map) = value else {
            return Ok(());
        };
        out.push('{')?;
        for (i, field) in fields.iter().enumerate() {
            if i > 0 {
                out.push_str(", ")?;
            }
            render_json_string(field.name(), out)?;
            out.push_str(": ")?;
            self.append(map.get(field.name()).unwrap_or(&Value::Null), out)?;
        }
        out.push('}')
    }
}

/// JSONB object-key ordering: shorter keys first, ties bytewise.
pub fn jsonb_key_cmp(a: &str, b: &str) -> Ordering {
    a.len()
        .cmp(&b.len())
        .then_with(|| a.as_bytes().cmp(b.as_bytes()))
}

fn render_json_string(s: &str, out: &mut ProductionString<'_>) -> Result<(), ValueRetentionError> {
    out.push('"')?;
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }?;
    }
    out.push('"')
}

// ---------------------------------------------------------------------
// Ordering and equality
// ---------------------------------------------------------------------

/// agtype type sort priority (verified against AGE 1.6.0):
/// path < edge < vertex < object < list < string < bool < number < null.
fn sort_priority(value: &Value) -> u8 {
    match entity_kind(value) {
        Some(EntityKind::Path) => 0,
        Some(EntityKind::Edge) => 1,
        Some(EntityKind::Vertex) => 2,
        None => match value {
            Value::Record(_) | Value::Map(_) | Value::Extension(_) | Value::Enum(_) => 3,
            Value::Array(_) | Value::LegacyVector(_) | Value::List(_) | Value::Row(_) => 4,
            Value::Json(text) | Value::JsonB(text) => json_sort_priority(text),
            Value::Void
            | Value::Str(_)
            | Value::FixedChar(_)
            | Value::Bytes(_)
            | Value::Temporal(_)
            | Value::TupleIdentifier(_)
            | Value::LogSequenceNumber(_) => 5,
            Value::Bool(_) => 6,
            Value::Int(_) | Value::Float(_) | Value::Decimal(_) => 7,
            Value::Null => 8,
            Value::Datum(_) | Value::BitString(_) => 9,
        },
    }
}

fn json_type_ordinal(text: &str) -> u8 {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::Null) => 0,
        Ok(serde_json::Value::String(_)) | Err(_) => 1,
        Ok(serde_json::Value::Number(number)) if number.is_i64() || number.is_u64() => 3,
        Ok(serde_json::Value::Number(_)) => 4,
        Ok(serde_json::Value::Bool(_)) => 5,
        Ok(serde_json::Value::Array(_)) => 9,
        Ok(serde_json::Value::Object(_)) => 10,
    }
}

fn json_type_name(text: &str) -> &'static str {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::Null) => "null",
        Ok(serde_json::Value::Bool(_)) => "boolean",
        Ok(serde_json::Value::Number(number)) if number.is_i64() || number.is_u64() => "integer",
        Ok(serde_json::Value::Number(_)) => "float",
        Ok(serde_json::Value::String(_)) | Err(_) => "string",
        Ok(serde_json::Value::Array(_)) => "list",
        Ok(serde_json::Value::Object(_)) => "map",
    }
}

fn json_sort_priority(text: &str) -> u8 {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::Object(_)) => 3,
        Ok(serde_json::Value::Array(_)) => 4,
        Ok(serde_json::Value::String(_)) | Err(_) => 5,
        Ok(serde_json::Value::Bool(_)) => 6,
        Ok(serde_json::Value::Number(_)) => 7,
        Ok(serde_json::Value::Null) => 8,
    }
}

/// Total order over agtype values, matching AGE's `ORDER BY`
/// semantics (ascending; `null` sorts last, so `DESC` puts it first).
pub fn cmp(a: &Value, b: &Value) -> Ordering {
    let pa = sort_priority(a);
    let pb = sort_priority(b);
    if pa != pb {
        return pa.cmp(&pb);
    }
    match (entity_kind(a), entity_kind(b)) {
        (Some(EntityKind::Vertex), Some(EntityKind::Vertex))
        | (Some(EntityKind::Edge), Some(EntityKind::Edge)) => entity_id(a).cmp(&entity_id(b)),
        (Some(EntityKind::Path), Some(EntityKind::Path)) => {
            let ea = path_elements(a).unwrap_or(&[]);
            let eb = path_elements(b).unwrap_or(&[]);
            cmp_slices(ea, eb)
        }
        _ => match (a, b) {
            (Value::Null, Value::Null) => Ordering::Equal,
            (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
            _ if is_number(a) && is_number(b) => cmp_numbers(a, b),
            (Value::Str(x), Value::Str(y)) => x.as_bytes().cmp(y.as_bytes()),
            (Value::List(x), Value::List(y)) => cmp_slices(x, y),
            (Value::Map(x), Value::Map(y)) => {
                // JSONB object ordering: pair count first, then pairs
                // in key order.
                x.len().cmp(&y.len()).then_with(|| {
                    let mut xs: Vec<(&String, &Value)> = x.iter().collect();
                    let mut ys: Vec<(&String, &Value)> = y.iter().collect();
                    xs.sort_by(|l, r| jsonb_key_cmp(l.0, r.0));
                    ys.sort_by(|l, r| jsonb_key_cmp(l.0, r.0));
                    for ((ka, va), (kb, vb)) in xs.iter().zip(ys.iter()) {
                        let key_cmp = jsonb_key_cmp(ka, kb);
                        if key_cmp != Ordering::Equal {
                            return key_cmp;
                        }
                        let val_cmp = cmp(va, vb);
                        if val_cmp != Ordering::Equal {
                            return val_cmp;
                        }
                    }
                    Ordering::Equal
                })
            }
            (Value::Bytes(x), Value::Bytes(y)) => x.cmp(y),
            (Value::Temporal(x), Value::Temporal(y)) => x.cmp(y),
            // Positions occupy distinct places within the string tier. Compare mixed
            // pairs by the same typed order so a spelling cannot split a numeric range.
            (Value::TupleIdentifier(_) | Value::LogSequenceNumber(_), _)
            | (_, Value::TupleIdentifier(_) | Value::LogSequenceNumber(_)) => a.cmp(b),
            // Mixed string-like fallbacks within the same priority tier.
            _ => render(a).cmp(&render(b)),
        },
    }
}

fn cmp_slices(a: &[Value], b: &[Value]) -> Ordering {
    for (x, y) in a.iter().zip(b.iter()) {
        let c = cmp(x, y);
        if c != Ordering::Equal {
            return c;
        }
    }
    a.len().cmp(&b.len())
}

fn is_number(v: &Value) -> bool {
    matches!(v, Value::Int(_) | Value::Float(_) | Value::Decimal(_))
}

fn cmp_numbers(a: &Value, b: &Value) -> Ordering {
    a.cmp(b)
}

/// agtype equality (`=` / `<>` with non-null operands): numbers
/// compare by value across int / float, everything else structurally
/// via the total order.
pub fn eq(a: &Value, b: &Value) -> bool {
    cmp(a, b) == Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vertex(id: u64, label: &str, props: &[(&str, Value)]) -> Vertex {
        let mut v = Vertex::new(id, label);
        for (k, val) in props {
            v.properties.insert((*k).into(), val.clone());
        }
        v
    }

    #[test]
    fn sql_graph_keys_use_the_cypher_order_and_release_both_operands() {
        use crate::{
            memory::{MemoryBudget, ProductionControl},
            CancellationToken, JSONValueDecoder,
        };
        let owner = CancellationToken::new();
        let reader = CancellationToken::new();
        let memory = MemoryBudget::new(1 << 20);
        let control = ProductionControl::new(&memory, &owner, &reader);
        let v =
            vertex_to_value(&vertex(2, "A", &[("text", Value::Str("a::path".into()))])).unwrap();
        let w = vertex_to_value(&vertex(10, "B", &[])).unwrap();
        let edge = edge_to_value(&Edge::new(1, 2, 10, "R")).unwrap();
        let path = path_to_value(vec![v.clone(), edge.clone(), w.clone()]);
        let values = [
            Value::Int(2),
            Value::Int(10),
            Value::Float(f64::NEG_INFINITY),
            Value::Float(f64::INFINITY),
            Value::Float(f64::NAN),
            Value::Str("::vertex".into()),
            v,
            w,
            edge,
            path,
        ];
        for left in &values {
            for right in &values {
                assert_eq!(
                    compare_sql(
                        &Value::Str(render(left)),
                        &Value::Str(render(right)),
                        &control
                    )
                    .unwrap(),
                    cmp(left, right)
                );
                assert_eq!(memory.used(), 0);
            }
        }
        let decimal = "2.25::numeric";
        assert_eq!(
            compare_sql(
                &Value::Str(decimal.into()),
                &Value::Str("10".into()),
                &control
            )
            .unwrap(),
            Ordering::Less
        );
        for text in [
            decimal,
            "NaN",
            "Infinity",
            "-Infinity",
            "[]::path",
            "{}::edge",
        ] {
            assert!(
                JSONValueDecoder::new(&memory, &owner).value(text).is_err(),
                "{text}"
            );
        }
        assert!(compare_sql(
            &Value::Str("[]::invalid".into()),
            &Value::Str("2".into()),
            &control
        )
        .is_err());
        reader.cancel();
        assert!(matches!(
            compare_sql(&Value::Str("2".into()), &Value::Str("10".into()), &control),
            Err(crate::json::JSONReadError::Cancelled(_))
        ));
        assert_eq!(memory.used(), 0);
    }

    #[test]
    fn renders_vertex_in_age_format() {
        let v = vertex(
            844_424_930_131_969,
            "Person",
            &[
                ("age", Value::Int(30)),
                ("name", Value::Str("Alice".into())),
            ],
        );
        assert_eq!(
            render(&vertex_to_value(&v).unwrap()),
            "{\"id\": 844424930131969, \"label\": \"Person\", \
             \"properties\": {\"age\": 30, \"name\": \"Alice\"}}::vertex"
        );
    }

    #[test]
    fn renders_edge_in_age_format() {
        let mut e = Edge::new(
            1_125_899_906_842_625,
            844_424_930_131_969,
            844_424_930_131_970,
            "KNOWS",
        );
        e.properties.insert("since".into(), Value::Int(2020));
        assert_eq!(
            render(&edge_to_value(&e).unwrap()),
            "{\"id\": 1125899906842625, \"label\": \"KNOWS\", \
             \"end_id\": 844424930131970, \"start_id\": 844424930131969, \
             \"properties\": {\"since\": 2020}}::edge"
        );
    }

    #[test]
    fn renders_path_with_suffix_at_end() {
        let a = vertex(1, "A", &[]);
        let b = vertex(2, "B", &[]);
        let e = Edge::new(10, 1, 2, "R");
        let path = path_to_value(vec![
            vertex_to_value(&a).unwrap(),
            edge_to_value(&e).unwrap(),
            vertex_to_value(&b).unwrap(),
        ]);
        let text = render(&path);
        assert!(text.starts_with("[{\"id\": 1, \"label\": \"A\""));
        assert!(text.ends_with("::vertex]::path"));
        assert!(text.contains("}::edge, {"));
    }

    #[test]
    fn map_keys_use_jsonb_order() {
        let mut map = BTreeMap::new();
        map.insert("aa".into(), Value::Int(2));
        map.insert("b".into(), Value::Int(1));
        assert_eq!(render(&Value::Map(map)), "{\"b\": 1, \"aa\": 2}");
    }

    #[test]
    fn float_formatting_matches_age() {
        assert_eq!(format_float_agtype(1.0 / 3.0), "0.3333333333333333");
        assert_eq!(
            format_float_agtype(9_223_372_036_854_775_807.0_f64),
            "9.223372036854776e+18"
        );
        assert_eq!(format_float_agtype(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(format_float_agtype(4.0), "4.0");
        assert_eq!(format_float_agtype(100.0), "100.0");
        assert_eq!(format_float_agtype(1_000_000.0), "1000000.0");
        assert_eq!(format_float_agtype(-0.0), "-0.0");
        assert_eq!(format_float_agtype(1e15), "1e+15");
        assert_eq!(format_float_agtype(1e14), "100000000000000.0");
        assert_eq!(format_float_agtype(0.0001), "0.0001");
        assert_eq!(format_float_agtype(0.00001), "1e-05");
        assert_eq!(format_float_agtype(1e100), "1e+100");
        assert_eq!(format_float_agtype(123_456_789.123), "123456789.123");
        assert_eq!(format_float_agtype(f64::NAN), "NaN");
        assert_eq!(format_float_agtype(f64::INFINITY), "Infinity");
        assert_eq!(format_float_agtype(f64::NEG_INFINITY), "-Infinity");
        assert_eq!(format_float_agtype(1.5), "1.5");
        assert_eq!(
            format_float_agtype(std::f64::consts::E),
            "2.718281828459045"
        );
    }

    #[test]
    fn float_pg_formatting_omits_integral_suffix() {
        assert_eq!(format_float_pg(1.0), "1");
        assert_eq!(format_float_pg(1.5), "1.5");
        assert_eq!(format_float_pg(100.0), "100");
    }

    #[test]
    fn scalar_rendering() {
        assert_eq!(render(&Value::Null), "null");
        assert_eq!(render(&Value::Bool(true)), "true");
        assert_eq!(render(&Value::Bool(false)), "false");
        assert_eq!(render(&Value::Int(42)), "42");
        assert_eq!(render(&Value::Str("a\"b\n".into())), "\"a\\\"b\\n\"");
        assert_eq!(
            render(&Value::List(vec![
                Value::Int(1),
                Value::Null,
                Value::Str("x".into()),
            ])),
            "[1, null, \"x\"]"
        );
    }

    #[test]
    fn total_order_matches_age_type_ranks() {
        let vertex_value = vertex_to_value(&vertex(1, "A", &[])).unwrap();
        let edge_value = edge_to_value(&Edge::new(2, 1, 1, "R")).unwrap();
        let path_value = path_to_value(vec![vertex_to_value(&vertex(1, "A", &[])).unwrap()]);
        let mut values = vec![
            Value::Null,
            Value::Float(2.5),
            Value::Int(1),
            Value::Bool(true),
            Value::Str("a".into()),
            Value::List(vec![Value::Int(1)]),
            Value::Map(BTreeMap::from([("x".to_string(), Value::Int(1))])),
            vertex_value.clone(),
            edge_value.clone(),
            path_value.clone(),
        ];
        values.sort_by(cmp);
        let ranks: Vec<u8> = values.iter().map(sort_priority).collect();
        assert_eq!(ranks, vec![0, 1, 2, 3, 4, 5, 6, 7, 7, 8]);
        // Number ties break by value: 1 before 2.5.
        assert_eq!(values[7], Value::Int(1));
        assert_eq!(values[8], Value::Float(2.5));
    }

    #[test]
    fn string_order_is_bytewise_not_length_first() {
        assert_eq!(
            cmp(&Value::Str("ab".into()), &Value::Str("b".into())),
            Ordering::Less
        );
    }

    #[test]
    fn positions_use_typed_order_even_inside_lists_and_among_strings() {
        let position = |value| Value::LogSequenceNumber(crate::LogSequenceNumber(value));
        let tuple = |block| Value::TupleIdentifier(crate::TupleIdentifier { block, offset: 1 });
        let values = [
            Value::Str("10/0".into()),
            Value::Str("2/0".into()),
            tuple(9),
            tuple(10),
            position(0xff),
            position(0x100),
            position(9 << 32),
            position(0x10 << 32),
            position(1 << 63),
            position(u64::MAX),
        ];
        for (i, a) in values.iter().enumerate() {
            for (j, b) in values.iter().enumerate() {
                assert_eq!(cmp(a, b), i.cmp(&j), "{a:?} vs {b:?}");
                assert_eq!(eq(a, b), i == j);
                assert_eq!(
                    cmp(&Value::List(vec![a.clone()]), &Value::List(vec![b.clone()])),
                    i.cmp(&j)
                );
            }
        }
    }

    #[test]
    fn numeric_equality_spans_int_and_float() {
        assert!(eq(&Value::Int(1), &Value::Float(1.0)));
        assert!(!eq(&Value::Int(1), &Value::Str("1".into())));
    }
}
