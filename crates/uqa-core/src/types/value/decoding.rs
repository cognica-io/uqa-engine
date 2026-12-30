//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Controlled construction preserves the ordinary value visitor's numeric and tagged representations.

use std::collections::BTreeMap;

use crate::{
    json::{decode_json_string_with_control, JSONReadError, JSONReader, JSONToken},
    memory::{Budgeted, BudgetedVec, MemoryBudget, ProductionControl},
    CancellationToken, DecimalValue, ValueRetentionError,
};

use super::{tagged::value_from_tagged_map_scoped, Value};

mod buffers;
mod root;
use buffers::{ArrayBuffer, FieldBuffer};
use root::FieldName;

type FieldVisitor<'a> = dyn FnMut(&str, Budgeted<Value>) -> Result<(), JSONReadError> + 'a;

/// Decode canonical values while reserving owned containers, strings and tagged payloads before allocation. Returned values retain their payload allowance; parser and conversion scratch is released before returning.
pub struct JSONValueDecoder<'a> {
    memory: &'a MemoryBudget,
    cancellation: &'a CancellationToken,
    invoking: &'a CancellationToken,
    depth_limit: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Representation {
    Tagged,
    Fields,
    AGType,
}

enum Container {
    Array(ArrayBuffer),
    Object(FieldBuffer),
    VisitedFields,
}

impl Value {
    pub(crate) async fn from_projected_json_fields<
        W: crate::json::JSONReadWork<Error = JSONReadError>,
    >(
        fields: crate::memory::Produced<BTreeMap<String, Value>>,
        control: ProductionControl<'_>,
        work: &mut W,
    ) -> Result<crate::memory::Produced<Self>, crate::types::work::JsonWorkError> {
        super::tagged::value_from_tagged_fields(
            fields,
            control,
            &mut crate::types::work::JsonWork(work),
        )
        .await
    }

    pub(crate) async fn from_projected_json_number<
        W: crate::json::JSONReadWork<Error = JSONReadError>,
    >(
        text: &str,
        control: ProductionControl<'_>,
        work: &mut W,
    ) -> Result<Option<crate::memory::Produced<Self>>, crate::types::work::JsonWorkError> {
        if let Some(value) = primitive_number(text) {
            return Ok(Some(control.finish(value, control.empty_reservation())?));
        }
        let Some(decimal) =
            DecimalValue::parse_with_work(text, &control, &mut crate::types::work::JsonWork(work))
                .await?
        else {
            return Ok(None);
        };
        let (decimal, memory) = decimal.into_parts();
        Ok(Some(control.finish(Self::Decimal(decimal), memory)?))
    }

    /// Apply the ordinary JSON visitor's private-number and tagged-object rules to decoded fields. The input reservation must cover its live entries, key capacities and nested payloads; conversion retains that allowance and moves recognized buffers.
    pub fn from_json_fields_budgeted(
        fields: Budgeted<BTreeMap<String, Value>>,
        cancellation: &CancellationToken,
    ) -> Result<Budgeted<Self>, JSONReadError> {
        let (fields, reservation) = fields.into_parts();
        let memory = reservation.budget().clone();
        JSONValueDecoder::new(&memory, cancellation).object(Budgeted::new(fields, reservation))
    }
}

impl<'a> JSONValueDecoder<'a> {
    pub fn new(memory: &'a MemoryBudget, cancellation: &'a CancellationToken) -> Self {
        Self {
            memory,
            cancellation,
            invoking: cancellation,
            depth_limit: crate::json::SERDE_CONTAINER_LIMIT,
        }
    }

    /// Keep the original input owner active while an independent caller consumes its values. Completed values retain their allocation owner independently of subsequent cancellation.
    #[must_use]
    pub fn with_invoking_cancellation(mut self, invoking: &'a CancellationToken) -> Self {
        self.invoking = invoking;
        self
    }

    fn control(&self) -> ProductionControl<'a> {
        ProductionControl::new(self.memory, self.cancellation, self.invoking)
    }

    fn text(&self, encoded: &[u8]) -> Result<Budgeted<String>, JSONReadError> {
        decode_json_string_with_control(encoded, &self.control())?
            .into_budgeted()
            .map_err(|_| unreachable!("controlled value string"))
    }

    /// Reduce the remaining container allowance when an owning format has already decoded outer containers. The ordinary serde value limit remains the maximum.
    #[must_use]
    pub fn with_depth_limit(mut self, depth_limit: usize) -> Self {
        self.depth_limit = depth_limit.min(crate::json::SERDE_CONTAINER_LIMIT);
        self
    }

    pub fn value(&self, text: &str) -> Result<Budgeted<Value>, JSONReadError> {
        self.read(text, Representation::Tagged, None)
    }

    /// Decode an object whose root keys are ordinary fields, including reserved tagged-value names. Nested field values keep normal tagged-value recognition.
    pub fn fields(&self, text: &str) -> Result<Budgeted<BTreeMap<String, Value>>, JSONReadError> {
        let (value, memory) = self.read(text, Representation::Fields, None)?.into_parts();
        let Value::Map(fields) = value else {
            unreachable!("field root is an object");
        };
        Ok(Budgeted::new(fields, memory))
    }

    /// Visit every root field occurrence in input order without constructing a
    /// root field map. Unescaped names borrow the input; nested values use the
    /// ordinary decoder, including conversion of overwritten or unselected
    /// fields. A collecting visitor must replace duplicate names and discard
    /// its staged output if decoding fails. Each value carries its own lease.
    pub fn visit_fields(
        &self,
        text: &str,
        visitor: &mut FieldVisitor<'_>,
    ) -> Result<(), JSONReadError> {
        self.read(text, Representation::Fields, Some(visitor))
            .map(|_| ())
    }

    fn scalar(&self, value: Value) -> Budgeted<Value> {
        Budgeted::new(value, self.memory.empty_reservation())
    }

    fn number(&self, text: &str) -> Result<Budgeted<Value>, JSONReadError> {
        self.control().check()?;
        if let Some(value) = primitive_number(text) {
            return Ok(self.scalar(value));
        }
        self.decimal(text)
    }

    fn decimal(&self, text: &str) -> Result<Budgeted<Value>, JSONReadError> {
        let decimal = DecimalValue::parse_with_control(text, &self.control())?
            .ok_or(JSONReadError::InvalidJSON)?;
        let (decimal, memory) = decimal.into_parts();
        Ok(Budgeted::new(
            Value::Decimal(decimal),
            memory.expect("controlled decimal input"),
        ))
    }

    fn object(
        &self,
        fields: Budgeted<BTreeMap<String, Value>>,
    ) -> Result<Budgeted<Value>, JSONReadError> {
        if fields.len() == 1 {
            if let Some(Value::Str(text)) =
                fields.get(crate::json::JSONScalarProtocol::installed().number)
            {
                return self.number(text);
            }
        }
        value_from_tagged_map_scoped(fields, self.cancellation, self.invoking).map_err(Into::into)
    }

    /// Decode the graph wire representation without interpreting user fields as internal JSON tags.
    pub(crate) fn agtype(&self, text: &str) -> Result<Budgeted<Value>, JSONReadError> {
        self.read(text, Representation::AGType, None)
    }

    fn field_name(&self, name: &str) -> Result<Budgeted<String>, JSONReadError> {
        Ok(self
            .control()
            .copy_text(name)?
            .into_budgeted()
            .unwrap_or_else(|_| unreachable!("admitted field name")))
    }

    fn entity(
        &self,
        mut fields: FieldBuffer,
        kind: crate::agtype::EntityKind,
    ) -> Result<Budgeted<Value>, JSONReadError> {
        fields.key(self.field_name(crate::agtype::AGTYPE_KIND_KEY)?);
        let (name, memory) = self.field_name(kind.name())?.into_parts();
        fields.push(Budgeted::new(Value::Str(name), memory))?;
        let (fields, memory) = fields.finish(&self.control())?.into_parts();
        Ok(Budgeted::new(Value::Map(fields), memory))
    }

    fn number_token(
        &self,
        text: &str,
        graph: bool,
        reader: &mut JSONReader<'_, '_>,
    ) -> Result<Budgeted<Value>, JSONReadError> {
        if graph {
            if reader.take_annotation(crate::agtype::NUMERIC) {
                return self.decimal(text);
            }
            return Ok(self.scalar(if let Ok(integer) = text.parse::<i64>() {
                Value::Int(integer)
            } else {
                Value::Float(text.parse().map_err(|_| JSONReadError::InvalidJSON)?)
            }));
        }
        // serde_json's arbitrary-precision visitor first emits an unsigned primitive when the complete token fits u64.
        if let Ok(value) = text.parse::<u64>() {
            Ok(self.scalar(i64::try_from(value).map_or(Value::Float(value as f64), Value::Int)))
        } else {
            self.number(text)
        }
    }

    fn finish_object(
        &self,
        fields: FieldBuffer,
        graph: bool,
        root_fields: bool,
        reader: &mut JSONReader<'_, '_>,
    ) -> Result<Budgeted<Value>, JSONReadError> {
        if graph {
            use crate::agtype::EntityKind;
            if let Some(kind) = [EntityKind::Vertex, EntityKind::Edge]
                .into_iter()
                .find(|kind| reader.take_annotation(kind.name()))
            {
                return self.entity(fields, kind);
            }
        }
        let fields = fields.finish(&self.control())?;
        if graph || root_fields {
            let (fields, memory) = fields.into_parts();
            Ok(Budgeted::new(Value::Map(fields), memory))
        } else {
            self.object(fields)
        }
    }

    fn read(
        &self,
        text: &str,
        representation: Representation,
        mut visitor: Option<&mut FieldVisitor<'_>>,
    ) -> Result<Budgeted<Value>, JSONReadError> {
        self.control().check()?;
        let mut reader =
            JSONReader::with_control(text, &self.control()).with_depth_limit(self.depth_limit);
        let mut stack = BudgetedVec::new(self.memory);
        let mut root = None;
        let mut root_key = None;
        let mut first = true;
        let field_root = representation == Representation::Fields;
        let graph = representation == Representation::AGType;
        let numbers: &[&[u8]] = if graph {
            &[b"Infinity", b"-Infinity", b"NaN"]
        } else {
            &[]
        };
        while let Some(event) = reader.next_with_numbers(numbers)? {
            if first && field_root && event.token != JSONToken::StartObject {
                return Err(JSONReadError::InvalidJSON);
            }
            first = false;
            let value = match event.token {
                JSONToken::Null => self.scalar(Value::Null),
                JSONToken::Bool(value) => self.scalar(Value::Bool(value)),
                JSONToken::Number(text) => self.number_token(text, graph, &mut reader)?,
                JSONToken::String(text) => {
                    let (text, memory) = self.text(text)?.into_parts();
                    Budgeted::new(Value::Str(text), memory)
                }
                JSONToken::Key(text) => {
                    match stack.last_mut() {
                        Some(Container::VisitedFields) => {
                            root_key = Some(FieldName::read(text, self)?);
                        }
                        Some(Container::Object(fields)) => {
                            fields.key(self.text(text)?);
                        }
                        _ => unreachable!("object key event"),
                    }
                    continue;
                }
                JSONToken::StartArray => {
                    stack.push(Container::Array(ArrayBuffer::new(self.memory)))?;
                    continue;
                }
                JSONToken::StartObject => {
                    stack.push(if stack.is_empty() && visitor.is_some() {
                        Container::VisitedFields
                    } else {
                        Container::Object(FieldBuffer::new(self.memory))
                    })?;
                    continue;
                }
                JSONToken::EndArray => {
                    let Some(Container::Array(values)) = stack.pop() else {
                        unreachable!("array end event");
                    };
                    let value = values.finish();
                    let kind = crate::agtype::EntityKind::Path;
                    if graph && reader.take_annotation(kind.name()) {
                        let mut fields = FieldBuffer::new(self.memory);
                        fields.key(self.field_name(crate::agtype::EntityField::Elements.name())?);
                        fields.push(value)?;
                        self.entity(fields, kind)?
                    } else {
                        value
                    }
                }
                JSONToken::EndObject => match stack.pop() {
                    Some(Container::VisitedFields) => self.scalar(Value::Null),
                    Some(Container::Object(fields)) => self.finish_object(
                        fields,
                        graph,
                        field_root && stack.is_empty(),
                        &mut reader,
                    )?,
                    _ => unreachable!("object end event"),
                },
            };
            match stack.last_mut() {
                Some(Container::Array(values)) => values.push(value)?,
                Some(Container::Object(fields)) => fields.push(value)?,
                Some(Container::VisitedFields) => {
                    let name = root_key.take().expect("root value follows its key");
                    visitor.as_mut().expect("field visitor")(name.as_str(), value)?;
                }
                None => root = Some(value),
            }
        }
        self.control().check()?;
        root.ok_or(JSONReadError::InvalidJSON)
    }
}

pub(super) fn primitive_number(text: &str) -> Option<Value> {
    if let Ok(integer) = text.parse::<i64>() {
        return Some(Value::Int(integer));
    }
    text.parse::<f64>()
        .ok()
        .filter(|float| float.is_finite())
        .map(Value::Float)
}

impl From<ValueRetentionError> for JSONReadError {
    fn from(error: ValueRetentionError) -> Self {
        match error {
            ValueRetentionError::Memory(error) => Self::Memory(error),
            ValueRetentionError::Cancelled(error) => Self::Cancelled(error),
            ValueRetentionError::Malformed { kind, reason } => Self::Malformed { kind, reason },
        }
    }
}

#[cfg(test)]
mod tests;
