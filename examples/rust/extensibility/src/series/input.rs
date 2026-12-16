//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Decode only JSON objects at the configuration and sample boundaries.
//! A delete has a key-only schema, including when a payload field is null.
use super::{
    codec::{Identity, Reading},
    ModelControl, ModelError, ModelResult, Value,
};
use serde::{
    de::{value::MapAccessDeserializer, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use std::marker::PhantomData;
use uqa_core::memory::BudgetedVec;

pub(super) struct Object<T>(pub T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(reader: D) -> Result<Self, D::Error> {
        struct OnlyMap<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for OnlyMap<T> {
            type Value = Object<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }
        reader.deserialize_map(OnlyMap(PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sample {
    series_id: i64,
    timestamp_ns: i64,
    sequence: i64,
    #[serde(deserialize_with = "binary64")]
    value: f64,
    quality: Option<i64>,
}

fn binary64<'de, D: Deserializer<'de>>(reader: D) -> Result<f64, D::Error> {
    let decimal = <&serde_json::value::RawValue>::deserialize(reader)?;
    decimal.get().parse().map_err(serde::de::Error::custom)
}

pub(super) enum Input {
    Append(Reading),
    Delete(Identity),
}

struct Batch<'a> {
    rows: &'a mut BudgetedVec<Input>,
    remove: bool,
    control: &'a ModelControl,
    failure: &'a mut Option<ModelError>,
}
impl<'de> Visitor<'de> for Batch<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSONB array of samples")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        loop {
            let input = if self.remove {
                let Some(Object(id)) = seq.next_element::<Object<Identity>>()? else {
                    return Ok(());
                };
                Input::Delete(id)
            } else {
                let Some(Object(sample)) = seq.next_element::<Object<Sample>>()? else {
                    return Ok(());
                };
                Input::Append(Reading {
                    id: Identity {
                        series: sample.series_id,
                        time: sample.timestamp_ns,
                        sequence: sample.sequence,
                    },
                    value: sample.value,
                    quality: sample.quality,
                })
            };
            if let Err(error) = self
                .control
                .check()
                .and_then(|()| self.rows.push(input).map_err(Into::into))
            {
                *self.failure = Some(error);
                return Err(serde::de::Error::custom("stopped decoding samples"));
            }
        }
    }
}

pub(super) fn parse(
    arguments: &[Value],
    remove: bool,
    control: &ModelControl,
) -> ModelResult<BudgetedVec<Input>> {
    let [Value::JsonB(text)] = arguments else {
        return Err(ModelError::Invalid("expected JSONB samples"));
    };
    let mut rows = BudgetedVec::new(control.memory());
    let mut failure = None;
    let mut reader = serde_json::Deserializer::from_str(text);
    reader
        .deserialize_seq(Batch {
            rows: &mut rows,
            remove,
            control,
            failure: &mut failure,
        })
        .and_then(|()| reader.end())
        .map_err(|_| failure.unwrap_or(ModelError::Invalid("invalid JSONB samples")))?;
    Ok(rows)
}
