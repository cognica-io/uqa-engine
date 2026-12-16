//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The command and migration paths share the same primary, secondary
//! and counter edits. The SQL statement owns all staged effects.
use super::{
    codec::{Identity, Key, Payload, Reading, ValueKey, TOTAL_KEY},
    layout::{APPEND, DELETE, SAMPLES, TIMES, TOTAL, VALUES},
    Action, Effect, HostResponse, Invocation, ModelCall, ModelControl, ModelError, ModelResult,
    NonZeroU32, Value,
};
use serde::{
    de::{SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use std::ops::Bound;
use uqa_core::memory::BudgetedVec;
use uqa_engine::extensions::models::{Change, ModelFormatID, Read, Selection};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    series_id: i64,
    timestamp_ns: i64,
    sequence: i64,
    value: Option<f64>,
    quality: Option<i64>,
}

impl Input {
    fn identity(&self) -> ModelResult<Identity> {
        if self.sequence < 0 {
            return Err(ModelError::Invalid("negative sequence"));
        }
        Ok(Identity {
            series: self.series_id,
            time: self.timestamp_ns,
            sequence: self.sequence,
        })
    }
}

struct Batch<'a> {
    rows: &'a mut BudgetedVec<Input>,
    control: &'a ModelControl,
    failure: &'a mut Option<ModelError>,
}
impl<'de> Visitor<'de> for Batch<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSONB array of samples")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(input) = seq.next_element()? {
            if let Err(error) = self
                .control
                .check()
                .and_then(|()| self.rows.push(input).map_err(Into::into))
            {
                *self.failure = Some(error);
                return Err(serde::de::Error::custom("stopped decoding samples"));
            }
        }
        Ok(())
    }
}

fn parse(arguments: &[Value], control: &ModelControl) -> ModelResult<BudgetedVec<Input>> {
    let [Value::JsonB(text)] = arguments else {
        return Err(ModelError::Invalid("expected JSONB samples"));
    };
    let mut rows = BudgetedVec::new(control.memory());
    let mut failure = None;
    let mut reader = serde_json::Deserializer::from_str(text);
    reader
        .deserialize_seq(Batch {
            rows: &mut rows,
            control,
            failure: &mut failure,
        })
        .and_then(|()| reader.end())
        .map_err(|_| failure.unwrap_or(ModelError::Invalid("invalid JSONB samples")))?;
    Ok(rows)
}

struct Edits {
    primary: Key,
    time: Key,
    value: ValueKey,
    payload: Payload,
}

impl Edits {
    fn new(row: Reading, format: ModelFormatID) -> ModelResult<Self> {
        Ok(Self {
            primary: row.id.primary(),
            time: row.id.time_key(),
            value: row.id.value_key(row.value),
            payload: row.payload(format)?,
        })
    }
    fn stage<'a>(&'a self, remove: bool, control: &ModelControl) -> ModelResult<Effect<'a>> {
        let replace = |section, key: &'a [u8], value: &'a [u8]| Change::Replace {
            section,
            key,
            expected: remove.then_some(value),
            replacement: (!remove).then_some(value),
        };
        Effect::stage(
            &[
                replace(SAMPLES, &self.primary, self.payload.bytes()),
                replace(TIMES, &self.time, &[]),
                replace(VALUES, &self.value, &[]),
                Change::Counter {
                    section: TOTAL,
                    key: TOTAL_KEY,
                    delta: if remove { -1 } else { 1 },
                },
            ],
            control,
        )
    }
}

enum Task {
    Create,
    Batch {
        rows: BudgetedVec<Input>,
        next: usize,
        remove: bool,
    },
    Migrate {
        source: ModelFormatID,
        more: bool,
    },
}

pub(super) struct Writer {
    task: Task,
    format: ModelFormatID,
    last: Option<Key>,
    pending: Option<Edits>,
    result: Value,
}

impl Writer {
    pub fn new(call: &ModelCall<'_>, control: &ModelControl) -> ModelResult<Self> {
        let task = match call.action {
            Action::Create => Task::Create,
            Action::Apply { operation } if matches!(operation.id, APPEND | DELETE) => Task::Batch {
                rows: parse(call.arguments, control)?,
                next: 0,
                remove: operation.id == DELETE,
            },
            Action::Migrate { source } => Task::Migrate {
                source: source.format.id,
                more: true,
            },
            _ => return Err(ModelError::Protocol("unknown time-series command")),
        };
        Ok(Self {
            task,
            format: call.definition.format.id,
            last: None,
            pending: None,
            result: Value::Null,
        })
    }

    fn advance(&mut self, control: &ModelControl) -> ModelResult<Effect<'_>> {
        let selection = match &mut self.task {
            Task::Create | Task::Migrate { more: false, .. } => return Ok(Effect::Complete(None)),
            Task::Migrate { more: true, .. } => Selection::Range {
                start: self
                    .last
                    .as_ref()
                    .map_or(Bound::Unbounded, |key| Bound::Excluded(key.as_slice())),
                end: Bound::Unbounded,
            },
            Task::Batch { rows, next, remove } => {
                let Some(input) = rows.get(*next) else {
                    self.result = Value::Int(
                        i64::try_from(*next).map_err(|_| ModelError::Limit("too many samples"))?,
                    );
                    return Ok(Effect::Complete(Some(&self.result)));
                };
                *next += 1;
                let id = input.identity()?;
                if !*remove {
                    let value = input.value.ok_or(ModelError::Invalid("missing value"))?;
                    let row = Reading {
                        id,
                        value,
                        quality: input.quality,
                    };
                    return self
                        .pending
                        .insert(Edits::new(row, self.format)?)
                        .stage(false, control);
                }
                if input.value.is_some() || input.quality.is_some() {
                    return Err(ModelError::Invalid("delete requires only the sample key"));
                }
                Selection::Key(self.last.insert(id.primary()))
            }
        };
        Ok(Effect::Read(Read {
            section: SAMPLES,
            selection,
            maximum_rows: NonZeroU32::MIN,
        }))
    }
}

impl Invocation for Writer {
    fn resume(
        &mut self,
        response: HostResponse<'_>,
        control: &ModelControl,
    ) -> ModelResult<Effect<'_>> {
        let page = match response {
            HostResponse::Begin | HostResponse::Staged => return self.advance(control),
            HostResponse::Page(page) => page,
            HostResponse::Consumed => return Err(ModelError::Protocol("rows from a mutation")),
        };
        let (row, remove) = match &mut self.task {
            Task::Migrate { source, more } => {
                let Some(entity) = page.records().first() else {
                    return Ok(Effect::Complete(None));
                };
                let row = Reading::decode(*source, entity.key(), entity.value())?;
                self.last = Some(row.id.primary());
                *more = page.has_more();
                (row, false)
            }
            Task::Batch { remove: true, .. } => {
                let [entity] = page.records() else {
                    return Err(ModelError::Invalid("missing sample"));
                };
                (
                    Reading::decode(self.format, entity.key(), entity.value())?,
                    true,
                )
            }
            _ => return Err(ModelError::Protocol("unexpected sample read")),
        };
        self.pending
            .insert(Edits::new(row, self.format)?)
            .stage(remove, control)
    }
}
