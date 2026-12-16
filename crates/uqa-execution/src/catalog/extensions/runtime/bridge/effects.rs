//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Translate an untrusted generator yield into a single borrowed effect.
//! The ordinary Execution driver owns all operation, field and storage checks.
use super::{
    transport::{self, Error},
    values,
};
use crate::catalog::extensions::runtime::models::{
    Change, Effect, ModelControl, ModelError, ModelResult, Read, Selection,
};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::{num::NonZeroU32, ops::Bound};
use uqa_core::{
    memory::{BudgetedVec, Produced, ProductionVec},
    DocId, Value,
};
use uqa_sql::catalog::extensions::models::SectionID;

type Bytes = Produced<Vec<u8>>;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Yield<'a> {
    Read {
        section: SectionID,
        #[serde(borrow)]
        selection: Bounds<'a>,
        maximum_rows: NonZeroU32,
    },
    Stage(&'a RawValue),
    Rows(&'a RawValue),
    Documents(&'a RawValue),
    Complete(Option<&'a RawValue>),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Bounds<'a> {
    Key(&'a RawValue),
    Range {
        #[serde(borrow)]
        start: Option<Endpoint<'a>>,
        #[serde(borrow)]
        end: Option<Endpoint<'a>>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Endpoint<'a> {
    Included(#[serde(borrow)] &'a RawValue),
    Excluded(&'a RawValue),
}

fn endpoint(bound: Option<Endpoint<'_>>, control: &ModelControl) -> ModelResult<Bound<Bytes>> {
    Ok(match bound {
        Some(Endpoint::Included(key)) => {
            Bound::Included(transport::bytes(key, control.production())?)
        }
        Some(Endpoint::Excluded(key)) => {
            Bound::Excluded(transport::bytes(key, control.production())?)
        }
        None => Bound::Unbounded,
    })
}

pub(super) enum Window {
    Key(Bytes),
    Range(Bound<Bytes>, Bound<Bytes>),
}
fn borrow(bound: &Bound<Bytes>) -> Bound<&[u8]> {
    bound.as_ref().map(|bytes| bytes.as_slice())
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Edit<'a> {
    Replace {
        section: SectionID,
        #[serde(borrow)]
        key: &'a RawValue,
        expected: Option<&'a RawValue>,
        replacement: Option<&'a RawValue>,
    },
    Counter {
        section: SectionID,
        #[serde(borrow)]
        key: &'a RawValue,
        delta: &'a str,
    },
}

pub(super) enum Mutation {
    Replace {
        section: SectionID,
        key: Bytes,
        expected: Option<Bytes>,
        replacement: Option<Bytes>,
    },
    Counter {
        section: SectionID,
        key: Bytes,
        delta: i64,
    },
}

impl Mutation {
    fn parse(item: &RawValue, control: &ModelControl) -> ModelResult<Self> {
        let bytes = |value: &RawValue| transport::bytes(value, control.production());
        Ok(match transport::parse(item)? {
            Edit::Replace {
                section,
                key,
                expected,
                replacement,
            } => Self::Replace {
                section,
                key: bytes(key)?,
                expected: expected.map(bytes).transpose()?,
                replacement: replacement.map(bytes).transpose()?,
            },
            Edit::Counter {
                section,
                key,
                delta,
            } => Self::Counter {
                section,
                key: bytes(key)?,
                delta: delta.parse().map_err(|_| Error::Protocol)?,
            },
        })
    }
    fn change(&self) -> Change<'_> {
        match self {
            Self::Replace {
                section,
                key,
                expected,
                replacement,
            } => Change::Replace {
                section: *section,
                key,
                expected: expected.as_ref().map(|bytes| bytes.as_slice()),
                replacement: replacement.as_ref().map(|bytes| bytes.as_slice()),
            },
            Self::Counter {
                section,
                key,
                delta,
            } => Change::Counter {
                section: *section,
                key,
                delta: *delta,
            },
        }
    }
}

pub(super) enum Output {
    Read(SectionID, Window, NonZeroU32),
    Stage(BudgetedVec<Mutation>),
    Rows(Produced<Vec<Value>>),
    Documents(BudgetedVec<DocId>),
    Complete(Option<Produced<Value>>),
}

impl Output {
    pub(super) fn decode(token: &RawValue, control: &ModelControl) -> ModelResult<Self> {
        let production = control.production();
        Ok(match transport::parse(token)? {
            Yield::Read {
                section,
                selection,
                maximum_rows,
            } => {
                let window = match selection {
                    Bounds::Key(key) => Window::Key(transport::bytes(key, production)?),
                    Bounds::Range { start, end } => {
                        Window::Range(endpoint(start, control)?, endpoint(end, control)?)
                    }
                };
                Self::Read(section, window, maximum_rows)
            }
            Yield::Stage(batch) => {
                let mut mutations = BudgetedVec::new(control.memory());
                transport::sequence::<ModelError>(batch, |item| {
                    control.check()?;
                    mutations.push(Mutation::parse(item, control)?)?;
                    Ok(())
                })?;
                Self::Stage(mutations)
            }
            Yield::Rows(batch) => {
                let mut cells = ProductionVec::new(production);
                transport::sequence::<ModelError>(batch, |item| {
                    cells.push_produced(values::value(item, control)?)?;
                    Ok(())
                })?;
                Self::Rows(cells.finish()?)
            }
            Yield::Documents(batch) => {
                let mut ids = BudgetedVec::new(control.memory());
                transport::sequence::<ModelError>(batch, |item| {
                    control.check()?;
                    ids.push(
                        transport::parse::<&str>(item)?
                            .parse()
                            .map_err(|_| Error::Protocol)?,
                    )?;
                    Ok(())
                })?;
                Self::Documents(ids)
            }
            Yield::Complete(result) => Self::Complete(
                result
                    .map(|token| values::value(token, control))
                    .transpose()?,
            ),
        })
    }

    pub(super) fn effect(&self, control: &ModelControl) -> ModelResult<Effect<'_>> {
        Ok(match self {
            Self::Read(section, window, maximum_rows) => {
                let selection = match window {
                    Window::Key(key) => Selection::Key(key),
                    Window::Range(start, end) => Selection::Range {
                        start: borrow(start),
                        end: borrow(end),
                    },
                };
                Effect::Read(Read {
                    section: *section,
                    selection,
                    maximum_rows: *maximum_rows,
                })
            }
            Self::Stage(mutations) => {
                let mut batch = BudgetedVec::new(control.memory());
                for mutation in &**mutations {
                    batch.push(mutation.change())?;
                }
                Effect::Stage(batch)
            }
            Self::Rows(cells) => Effect::Rows(cells),
            Self::Documents(ids) => Effect::Documents(ids),
            Self::Complete(result) => Effect::Complete(result.as_deref()),
        })
    }
}
