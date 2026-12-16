//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Use the chosen section for traversal. Secondary entries qualify a single
//! primary-key lookup. All query bounds remain residual checks on the row.
use super::{
    codec::{counter, value_bound, Identity, Key, Reading, TOTAL_KEY, VALUE_KEY_BYTES},
    layout::{BY_VALUE, COUNT, QUALITY, RANGE, SAMPLES, TIMES, TOTAL, VALUES, WINDOW},
    Effect, HostResponse, Invocation, ModelControl, ModelError, ModelResult, NonZeroU32, Value,
};
use std::ops::{Bound, Range};
use uqa_engine::extensions::models::{
    AccessPath, ModelFormatID, OperationID, Page, Read, SectionID, Selection,
};

struct Window {
    series: Option<i64>,
    times: Range<i64>,
    values: Option<Range<f64>>,
}
impl Window {
    fn bind(operation: OperationID, arguments: &[Value]) -> ModelResult<Self> {
        let (series, arguments) = match (operation, arguments) {
            (WINDOW, args) => (None, args),
            (_, [Value::Int(series), rest @ ..]) => (Some(*series), rest),
            _ => return Err(ModelError::Invalid("missing series")),
        };
        let [Value::Int(start), Value::Int(end), extra @ ..] = arguments else {
            return Err(ModelError::Invalid("expected series and two time bounds"));
        };
        if start > end {
            return Err(ModelError::Invalid("reversed time bounds"));
        }
        let values = match (operation, extra) {
            (RANGE, []) => None,
            (BY_VALUE | WINDOW, [Value::Float(low), Value::Float(high)])
                if low.is_finite() && high.is_finite() && low <= high =>
            {
                Some(*low..*high)
            }
            _ => return Err(ModelError::Invalid("invalid value bounds")),
        };
        Ok(Self {
            series,
            times: *start..*end,
            values,
        })
    }
    fn contains(&self, id: Identity) -> bool {
        self.series.is_none_or(|series| id.series == series) && self.times.contains(&id.time)
    }

    fn bounds(&self, section: SectionID) -> ModelResult<Option<(Boundary, Boundary)>> {
        match section {
            SAMPLES if self.series.is_none() => Ok(None),
            SAMPLES | TIMES => {
                let key = |time| {
                    let id = Identity {
                        series: if section == TIMES {
                            i64::MIN
                        } else {
                            self.series.unwrap_or(i64::MIN)
                        },
                        time,
                        sequence: 0,
                    };
                    let bytes = if section == TIMES {
                        id.time_key()
                    } else {
                        id.primary()
                    };
                    Boundary::from_slice(&bytes)
                };
                Ok(Some((key(self.times.start)?, key(self.times.end)?)))
            }
            VALUES => self
                .values
                .as_ref()
                .map(|values| {
                    Ok((
                        Boundary::from_slice(&value_bound(values.start))?,
                        Boundary::from_slice(&value_bound(values.end))?,
                    ))
                })
                .transpose(),
            _ => Err(ModelError::Protocol("invalid time-series path")),
        }
    }
}

struct Boundary {
    bytes: [u8; VALUE_KEY_BYTES],
    len: usize,
}
impl Boundary {
    fn from_slice(suffix: &[u8]) -> ModelResult<Self> {
        let mut bytes = [0; VALUE_KEY_BYTES];
        bytes
            .get_mut(..suffix.len())
            .ok_or(ModelError::Corrupt("invalid index key"))?
            .copy_from_slice(suffix);
        Ok(Self {
            bytes,
            len: suffix.len(),
        })
    }
    fn key(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

struct Cursor {
    window: Window,
    section: SectionID,
    bounds: Option<(Boundary, Boundary)>,
    after: Option<Boundary>,
    lookup: Option<Key>,
    more: bool,
}
impl Cursor {
    fn read(&self) -> Effect<'_> {
        if let Some(key) = &self.lookup {
            return one(SAMPLES, Selection::Key(key));
        }
        if !self.more {
            return Effect::Complete(None);
        }
        let (mut start, end) = self
            .bounds
            .as_ref()
            .map_or((Bound::Unbounded, Bound::Unbounded), |(left, right)| {
                (Bound::Included(left.key()), Bound::Excluded(right.key()))
            });
        if let Some(last) = &self.after {
            start = Bound::Excluded(last.key());
        }
        one(self.section, Selection::Range { start, end })
    }

    fn consume(&mut self, format: ModelFormatID, page: &Page) -> ModelResult<Option<Reading>> {
        if let Some(key) = self.lookup.take() {
            let [entity] = page.records() else {
                return Err(ModelError::Corrupt("dangling sample index"));
            };
            let reading = Reading::decode(format, &key, entity.value())?;
            if self.section == VALUES
                && self.after.as_ref().map(Boundary::key)
                    != Some(reading.id.value_key(reading.value).as_slice())
            {
                return Err(ModelError::Corrupt("stale sample value index"));
            }
            return Ok(Some(reading));
        }
        self.more = page.has_more();
        let Some(record) = page.records().first() else {
            return Ok(None);
        };
        self.after = Some(Boundary::from_slice(record.key())?);
        let id = Identity::decode(self.section, record.key())?;
        if !self.window.contains(id) {
            return Ok(None);
        }
        if self.section == SAMPLES {
            return Reading::decode(format, record.key(), record.value()).map(Some);
        }
        self.lookup = Some(id.primary());
        Ok(None)
    }
}

fn one(section: SectionID, selection: Selection<'_>) -> Effect<'_> {
    Effect::Read(Read {
        section,
        selection,
        maximum_rows: NonZeroU32::MIN,
    })
}

pub(super) struct Scan {
    format: ModelFormatID,
    cursor: Option<Cursor>,
    output: [Value; 5],
}

impl Scan {
    pub fn new(
        format: ModelFormatID,
        operation: OperationID,
        path: &AccessPath,
        access: uqa_engine::extensions::models::AccessProposal<'_>,
        arguments: &[Value],
    ) -> ModelResult<Self> {
        if access.predicate != super::optimizer::predicate(operation, path.section)
            || access.revision != NonZeroU32::MIN
            || !access.payload.is_empty()
        {
            return Err(ModelError::Protocol("invalid sample access proposal"));
        }
        let cursor = if operation == COUNT {
            None
        } else {
            let window = Window::bind(operation, arguments)?;
            let bounds = window.bounds(path.section)?;
            let more =
                !window.times.is_empty() && window.values.as_ref().is_none_or(|r| r.start < r.end);
            Some(Cursor {
                window,
                section: path.section,
                bounds,
                more,
                after: None,
                lookup: None,
            })
        };
        Ok(Self {
            format,
            cursor,
            output: std::array::from_fn(|_| Value::Null),
        })
    }

    fn count<'a>(output: &'a mut [Value], response: &HostResponse<'_>) -> ModelResult<Effect<'a>> {
        match response {
            HostResponse::Begin => Ok(one(TOTAL, Selection::Key(TOTAL_KEY))),
            HostResponse::Page(page) => {
                output[0] = Value::Int(
                    page.records()
                        .first()
                        .map_or(Ok(0), |record| counter(record.value()))?,
                );
                Ok(Effect::Rows(&output[..1]))
            }
            HostResponse::Consumed => Ok(Effect::Complete(None)),
            HostResponse::Staged => Err(ModelError::Protocol("write while reading a count")),
        }
    }
}
impl Invocation for Scan {
    fn resume(&mut self, response: HostResponse<'_>, _: &ModelControl) -> ModelResult<Effect<'_>> {
        let Some(cursor) = &mut self.cursor else {
            return Self::count(&mut self.output, &response);
        };
        match response {
            HostResponse::Begin | HostResponse::Consumed => Ok(cursor.read()),
            HostResponse::Page(page) => {
                let Some(reading) = cursor.consume(self.format, page)? else {
                    return Ok(cursor.read());
                };
                if cursor
                    .window
                    .values
                    .as_ref()
                    .is_some_and(|bounds| !bounds.contains(&reading.value))
                {
                    return Ok(cursor.read());
                }
                self.output = [
                    Value::Int(reading.id.series),
                    Value::Int(reading.id.time),
                    Value::Int(reading.id.sequence),
                    Value::Float(reading.value),
                    reading.quality.map_or(Value::Null, Value::Int),
                ];
                let width = self.output.len() - usize::from(self.format != QUALITY);
                Ok(Effect::Rows(&self.output[..width]))
            }
            HostResponse::Staged => Err(ModelError::Protocol("write while reading samples")),
        }
    }
}
