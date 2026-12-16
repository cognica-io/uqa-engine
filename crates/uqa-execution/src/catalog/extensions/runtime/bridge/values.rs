//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL argument slots and model output cells. Full-width integers and IEEE
//! bit patterns cross JavaScript as decimal strings, including negative zero.
use super::transport::{self, Error};
use crate::catalog::extensions::runtime::models::{ModelControl, ModelError, ModelResult};
use serde::{ser::SerializeSeq, Deserialize, Serialize, Serializer};
use serde_json::value::RawValue;
use std::{fmt::Display, num::NonZeroU32};
use uqa_core::{
    memory::{Produced, ProductionControl},
    JsonValueDecoder, Value, ValueSerialization,
};
use uqa_sql::catalog::extensions::{
    models::{FieldDomain, ModelArgument, ModelField},
    TypeExportKey,
};

pub(super) struct Text<T>(pub(super) T);
impl<T: Display> Serialize for Text<T> {
    fn serialize<S: Serializer>(&self, output: S) -> Result<S::Ok, S::Error> {
        output.collect_str(&self.0)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Cell<'a, V> {
    Integer(Text<i64>),
    Float(Text<u64>),
    Value(V),
    Extension {
        export: TypeExportKey,
        format: NonZeroU32,
        bytes: &'a [u8],
    },
}

pub(super) enum Slots<'a> {
    Planning(&'a [ModelArgument<'a>]),
    Execution(&'a [Value]),
}

pub(super) struct Arguments<'a> {
    fields: &'a [ModelField],
    slots: Slots<'a>,
    context: ValueSerialization<'a>,
}

impl<'a> Arguments<'a> {
    pub(super) fn new(
        fields: &'a [ModelField],
        slots: Slots<'a>,
        control: ProductionControl<'a>,
    ) -> Self {
        Self {
            fields,
            slots,
            context: ValueSerialization::new(control),
        }
    }
    pub(super) fn encode(
        &self,
        request: &impl Serialize,
        control: ProductionControl<'_>,
    ) -> transport::Result<Produced<String>> {
        let encoded = transport::encode(request, control);
        if let Some(error) = self.context.take_error() {
            return Err(error.into());
        }
        encoded
    }
}

impl Serialize for Arguments<'_> {
    fn serialize<S: Serializer>(&self, output: S) -> Result<S::Ok, S::Error> {
        let mut seq = output.serialize_seq(Some(self.fields.len()))?;
        for (index, field) in self.fields.iter().enumerate() {
            let slot = match &self.slots {
                Slots::Planning(slots) => slots[index],
                Slots::Execution(values) => ModelArgument::Known(&values[index]),
            };
            let cell = match slot {
                ModelArgument::Known(Value::Int(value)) => Cell::Integer(Text(*value)),
                ModelArgument::Known(Value::Float(value)) => Cell::Float(Text(value.to_bits())),
                ModelArgument::Known(Value::Extension(value)) => {
                    let FieldDomain::Export(export) = field.domain else {
                        return Err(serde::ser::Error::custom(
                            "extension argument without an export",
                        ));
                    };
                    Cell::Extension {
                        export,
                        format: value.identity().format,
                        bytes: value.payload(),
                    }
                }
                ModelArgument::Known(value) => Cell::Value(self.context.value(value)),
                ModelArgument::Parameter => {
                    seq.serialize_element("parameter")?;
                    continue;
                }
                ModelArgument::Outer => {
                    seq.serialize_element("outer")?;
                    continue;
                }
                ModelArgument::Expression => {
                    seq.serialize_element("expression")?;
                    continue;
                }
            };
            seq.serialize_element(&cell)?;
        }
        seq.end()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum Output<'a> {
    Integer(&'a str),
    Float(&'a str),
    Value(&'a RawValue),
    Extension {
        export: TypeExportKey,
        format: NonZeroU32,
        #[serde(borrow)]
        bytes: &'a RawValue,
    },
}

fn host_value(
    token: &str,
    decoder: &JsonValueDecoder<'_>,
) -> ModelResult<uqa_core::memory::Budgeted<Value>> {
    let value = decoder.value(token).map_err(Error::from)?;
    if uqa_sql::expr::datums::contains_datum(&value) {
        return Err(ModelError::Protocol("opaque SQL datum from host"));
    }
    Ok(value)
}

pub(super) fn value(token: &RawValue, control: &ModelControl) -> ModelResult<Produced<Value>> {
    let production = control.production();
    let value = match transport::parse::<Output<'_>>(token)? {
        Output::Integer(text) => Value::Int(text.parse().map_err(|_| Error::Protocol)?),
        Output::Float(text) => {
            Value::Float(f64::from_bits(text.parse().map_err(|_| Error::Protocol)?))
        }
        Output::Value(token) => {
            let decoder = JsonValueDecoder::new(control.memory(), control.cancellation());
            let (value, memory) = host_value(token.get(), &decoder)?.into_parts();
            return Ok(production.finish(value, Some(memory))?);
        }
        Output::Extension {
            export,
            format,
            bytes,
        } => control.output_value(export, format, &transport::bytes(bytes, production)?)?,
    };
    Ok(production.finish(value, production.empty_reservation())?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_host_values_cannot_supply_physical_sql_datums() {
        let memory = uqa_core::memory::MemoryBudget::new(1 << 16);
        let token = uqa_core::CancellationToken::new();
        let decoder = JsonValueDecoder::new(&memory, &token);
        let datum =
            r#"{"$uqa_type":"datum","type_oid":1700,"offset":32,"hex":"020000000b7461696c"}"#;
        for data in [
            datum.to_owned(),
            format!("[1,{datum}]"),
            format!(r#"{{"fields":[{{"answer":{datum}}}]}}"#),
        ] {
            assert!(matches!(
                host_value(&data, &decoder),
                Err(ModelError::Protocol("opaque SQL datum from host"))
            ));
            assert_eq!(memory.used(), 0);
        }
        assert!(host_value(r#"{"fields":[{"answer":42}]}"#, &decoder).is_ok());
    }
}
