//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A C callback submits one owned effect. The ordinary model driver validates
//! it and advances the operation after the callback has left its scope.
use super::{id, submit};
use crate::{
    abi::{UQABytesView, UQAStatus},
    boundary,
    callback::Callbacks,
    error::UQAError,
    value::UQAValue,
};
use std::{num::NonZeroU32, ops::Bound};
use uqa_core::{
    memory::{BudgetedVec, Produced, ProductionVec},
    Value,
};
use uqa_engine::extensions::{
    bridge::{Mutation, Output, Window},
    models::{ModelControl, ModelError, ModelResult, SectionID},
    TypeExportKey,
};

#[repr(C)]
pub struct UQAModelBound {
    key: UQABytesView,
    inclusive: u8,
}
#[repr(C)]
pub struct UQAModelCell {
    value: *const UQAValue,
    export_id: u32,
    format: u32,
    payload: UQABytesView,
}

type Bytes = Produced<Vec<u8>>;

fn copy(control: &ModelControl, bytes: &[u8]) -> boundary::Result<Bytes> {
    let mut output = ProductionVec::new(control.production());
    output.extend_from_slice(bytes)?;
    Ok(output.finish()?)
}

/// The C view lives until the submission helper returns.
#[allow(unsafe_code)]
unsafe fn optional(
    control: &ModelControl,
    view: *const UQABytesView,
) -> boundary::Result<Option<Bytes>> {
    if view.is_null() {
        return Ok(None);
    }
    let view = boundary::input(view)?;
    copy(control, boundary::span(view.data, view.size)?).map(Some)
}

/// The caller retains the bound and key only for this call.
#[allow(unsafe_code)]
unsafe fn endpoint(
    control: &ModelControl,
    view: *const UQAModelBound,
) -> boundary::Result<Bound<Bytes>> {
    if view.is_null() {
        return Ok(Bound::Unbounded);
    }
    let bound = boundary::input(view)?;
    let key = copy(control, boundary::span(bound.key.data, bound.key.size)?)?;
    match bound.inclusive {
        0 => Ok(Bound::Excluded(key)),
        1 => Ok(Bound::Included(key)),
        _ => Err(UQAError::invalid("bound inclusion must be zero or one")),
    }
}

// A payload validator can itself be a C callback. Defer that conversion
// until the producer has returned, while the original model lease is live.
enum Cell {
    Value(Produced<Value>),
    Payload(TypeExportKey, NonZeroU32, Bytes),
}
impl Cell {
    #[allow(unsafe_code)]
    unsafe fn capture(view: &UQAModelCell, control: &ModelControl) -> boundary::Result<Self> {
        if view.value.is_null() {
            return Ok(Self::Payload(
                TypeExportKey(id(view.export_id)?),
                id(view.format)?,
                copy(
                    control,
                    boundary::span(view.payload.data, view.payload.size)?,
                )?,
            ));
        }
        if view.export_id != 0
            || view.format != 0
            || !view.payload.data.is_null()
            || view.payload.size != 0
        {
            return Err(UQAError::invalid("cell must have one representation"));
        }
        let value = boundary::input(view.value)?;
        let _call = value
            .session
            .as_ref()
            .map(|s| s.enter_value())
            .transpose()?;
        let native = value
            .raw()
            .ok_or_else(|| UQAError::invalid("expected a scalar model cell"))?;
        Ok(Self::Value(control.production().copy_value(native)?))
    }
    fn finish(self, control: &ModelControl) -> ModelResult<Produced<Value>> {
        match self {
            Self::Value(value) => Ok(value),
            Self::Payload(key, format, bytes) => {
                let value = control.output_value(key, format, &bytes)?;
                let production = control.production();
                Ok(production.finish(value, production.empty_reservation())?)
            }
        }
    }
}

enum Submission {
    Ready(Output),
    Rows(BudgetedVec<Cell>),
    Result(Cell),
}
impl Submission {
    fn finish(self, control: &ModelControl) -> ModelResult<Output> {
        Ok(match self {
            Self::Ready(output) => output,
            Self::Rows(batch) => {
                let mut cells = ProductionVec::new(control.production());
                let (batch, _memory) = batch.into_parts();
                for cell in batch {
                    cells.push_produced(cell.finish(control)?)?;
                }
                Output::Rows(cells.finish()?)
            }
            Self::Result(result) => Output::Complete(Some(result.finish(control)?)),
        })
    }
}

pub struct UQAModelStep<'a> {
    callbacks: &'a Callbacks<'a>,
    control: &'a ModelControl,
    output: Option<Submission>,
}

impl<'a> UQAModelStep<'a> {
    pub(super) fn new(callbacks: &'a Callbacks<'a>, control: &'a ModelControl) -> Self {
        Self {
            callbacks,
            control,
            output: None,
        }
    }
    pub(super) fn finish(self) -> ModelResult<Output> {
        self.output
            .ok_or(ModelError::Protocol(
                "model resume did not submit an effect",
            ))?
            .finish(self.control)
    }

    fn assign(
        &mut self,
        build: impl FnOnce(&ModelControl) -> boundary::Result<Submission>,
    ) -> boundary::Result<UQAStatus> {
        submit(self.callbacks, || {
            if self.output.is_some() {
                return Err(UQAError::state("model step already has an effect"));
            }
            self.output = Some(build(self.control)?);
            Ok(())
        })
    }

    fn stage(
        &mut self,
        build: impl FnOnce(&ModelControl) -> boundary::Result<Mutation>,
    ) -> boundary::Result<UQAStatus> {
        submit(self.callbacks, || {
            let batch = self.output.get_or_insert_with(|| {
                Submission::Ready(Output::Stage(BudgetedVec::new(self.control.memory())))
            });
            let Submission::Ready(Output::Stage(changes)) = batch else {
                return Err(UQAError::state("model step already has another effect"));
            };
            changes.push(build(self.control)?)?;
            Ok(())
        })
    }
}

ffi_fn!(uqa_model_step_read_key(step: *mut UQAModelStep<'_>, section: u32, key: *const u8, size: usize) {
    boundary::input_mut(step)?.assign(|control| {
        let key = copy(control, boundary::span(key, size)?)?;
        Ok(Submission::Ready(Output::Read(
            SectionID(id(section)?),
            Window::Key(key),
            NonZeroU32::MIN,
        )))
    })
});
ffi_fn!(uqa_model_step_read_range(
    step: *mut UQAModelStep<'_>,
    section: u32,
    lower: *const UQAModelBound,
    upper: *const UQAModelBound,
    maximum_rows: u32,
) {
    boundary::input_mut(step)?.assign(|control| {
        let window = Window::Range(endpoint(control, lower)?, endpoint(control, upper)?);
        Ok(Submission::Ready(Output::Read(
            SectionID(id(section)?),
            window,
            id(maximum_rows)?,
        )))
    })
});
ffi_fn!(uqa_model_step_replace(
    step: *mut UQAModelStep<'_>,
    section: u32,
    key: *const u8,
    size: usize,
    expected: *const UQABytesView,
    replacement: *const UQABytesView,
) {
    boundary::input_mut(step)?.stage(|control| {
        Ok(Mutation::Replace {
            section: SectionID(id(section)?),
            key: copy(control, boundary::span(key, size)?)?,
            expected: optional(control, expected)?,
            replacement: optional(control, replacement)?,
        })
    })
});
ffi_fn!(uqa_model_step_counter(
    step: *mut UQAModelStep<'_>,
    section: u32,
    key: *const u8,
    size: usize,
    delta: i64,
) {
    boundary::input_mut(step)?.stage(|control| {
        Ok(Mutation::Counter {
            section: SectionID(id(section)?),
            key: copy(control, boundary::span(key, size)?)?,
            delta,
        })
    })
});
ffi_fn!(uqa_model_step_emit_rows(step: *mut UQAModelStep<'_>, cells: *const UQAModelCell, count: usize) {
    boundary::input_mut(step)?.assign(|control| {
        let mut batch = BudgetedVec::new(control.memory());
        for cell in boundary::span(cells, count)? {
            batch.push(Cell::capture(cell, control)?)?;
        }
        Ok(Submission::Rows(batch))
    })
});
ffi_fn!(uqa_model_step_emit_documents(step: *mut UQAModelStep<'_>, ids: *const u64, count: usize) {
    boundary::input_mut(step)?.assign(|control| {
        let mut batch = BudgetedVec::new(control.memory());
        batch.extend_from_slice(boundary::span(ids, count)?)?;
        Ok(Submission::Ready(Output::Documents(batch)))
    })
});
ffi_fn!(uqa_model_step_complete(step: *mut UQAModelStep<'_>, result: *const UQAModelCell) {
    boundary::input_mut(step)?.assign(|control| {
        if result.is_null() {
            Ok(Submission::Ready(Output::Complete(None)))
        } else {
            Ok(Submission::Result(Cell::capture(
                boundary::input(result)?,
                control,
            )?))
        }
    })
});
