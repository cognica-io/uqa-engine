//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The command and migration paths share the same primary, secondary
//! and counter edits. The SQL statement owns all staged effects.
use super::{
    codec::{Key, Reading, TOTAL_KEY},
    input::{parse, Input},
    layout::{APPEND, DELETE, SAMPLES, TIMES, TOTAL, VALUES},
    number::Bytes,
    Action, Effect, HostResponse, Invocation, ModelCall, ModelControl, ModelError, ModelResult,
    NonZeroU32, Value,
};
use std::ops::Bound;
use uqa_core::memory::BudgetedVec;
use uqa_engine::extensions::models::{Change, ModelFormatID, Read, Selection};

struct Edits {
    primary: Key,
    time: Key,
    value: Bytes,
    payload: Bytes,
}

impl Edits {
    fn new(row: &Reading, format: ModelFormatID, control: &ModelControl) -> ModelResult<Self> {
        Ok(Self {
            primary: row.id.primary(),
            time: row.id.time_key(),
            value: row.id.value_key(&row.value, control)?,
            payload: row.payload(format, control)?,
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
                replace(SAMPLES, &self.primary, &self.payload),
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
                rows: parse(
                    call.definition.format.id,
                    call.arguments,
                    operation.id == DELETE,
                    control,
                )?,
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
            Task::Batch { rows, next, .. } => {
                let Some(input) = rows.get(*next) else {
                    self.result = Value::Int(
                        i64::try_from(*next).map_err(|_| ModelError::Limit("too many samples"))?,
                    );
                    return Ok(Effect::Complete(Some(&self.result)));
                };
                *next += 1;
                match input {
                    Input::Append(row) => {
                        return self
                            .pending
                            .insert(Edits::new(row, self.format, control)?)
                            .stage(false, control)
                    }
                    Input::Delete(id) => {
                        if id.sequence < 0 {
                            return Err(ModelError::Invalid("negative sequence"));
                        }
                        Selection::Key(self.last.insert(id.primary()))
                    }
                }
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
                let mut row = Reading::decode(*source, entity.key(), entity.value(), control)?;
                row.value = row.value.upgrade(self.format, control)?;
                self.last = Some(row.id.primary());
                *more = page.has_more();
                (row, false)
            }
            Task::Batch { remove: true, .. } => {
                let [entity] = page.records() else {
                    return Err(ModelError::Invalid("missing sample"));
                };
                (
                    Reading::decode(self.format, entity.key(), entity.value(), control)?,
                    true,
                )
            }
            _ => return Err(ModelError::Protocol("unexpected sample read")),
        };
        self.pending
            .insert(Edits::new(&row, self.format, control)?)
            .stage(remove, control)
    }
}
