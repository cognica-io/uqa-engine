//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native model callbacks. The SQL executor drives resumption, cancellation
//! and record validation. A state is owned by one invocation at a time.
#![allow(unsafe_code)]

use super::{
    id, message, planning::Optimizer, registration_error, required, views::Arguments,
    UQAModelAccess, UQAModelArgument, UQAModelDefinition, UQAModelLimits, UQAModelOptimizer,
    UQAModelRecord, UQAModelStep,
};
use crate::{
    abi::{
        UQAStatus, UQA_ERROR_INVALID_ARGUMENT, UQA_MODEL_APPLY, UQA_MODEL_BEGIN,
        UQA_MODEL_CONSUMED, UQA_MODEL_CREATE, UQA_MODEL_MIGRATE, UQA_MODEL_PAGE, UQA_MODEL_SCAN,
        UQA_MODEL_STAGED, UQA_OK,
    },
    boundary,
    callback::Callbacks,
    error::UQAError,
    udf::{DestroyState, Resource, SharedData},
};
use std::ffi::c_void;
use uqa_core::memory::{BudgetedVec, MemoryBudget};
use uqa_engine::extensions::{
    bridge::Output,
    models::{
        Action, Definition, Effect, HostResponse, Invocation, ModelArgument, ModelCall,
        ModelControl, ModelError, ModelExportKey, ModelImplementation, ModelOptimizer, ModelResult,
        Projection, Section,
    },
    Deployment,
};

#[repr(C)]
pub struct UQAModelCall {
    definition: UQAModelDefinition,
    limits: UQAModelLimits,
    kind: u32,
    operation: u32,
    arguments: *const UQAModelArgument,
    argument_count: usize,
    access: UQAModelAccess,
    documents: u8,
    source: UQAModelDefinition,
}

impl UQAModelCall {
    fn view(call: &ModelCall<'_>, arguments: &Arguments, control: &ModelControl) -> Self {
        let mut view = Self {
            definition: call.definition.into(),
            limits: control.limits().into(),
            kind: UQA_MODEL_CREATE,
            operation: 0,
            arguments: arguments.slots.as_ptr(),
            argument_count: arguments.slots.len(),
            access: UQAModelAccess::default(),
            documents: 0,
            source: UQAModelDefinition::default(),
        };
        match &call.action {
            Action::Create => {}
            Action::Scan {
                operation,
                access,
                projection,
                ..
            } => {
                view.kind = UQA_MODEL_SCAN;
                view.operation = operation.id.0.get();
                view.access = (*access).into();
                view.documents = u8::from(*projection == Projection::Documents);
            }
            Action::Apply { operation } => {
                view.kind = UQA_MODEL_APPLY;
                view.operation = operation.id.0.get();
            }
            Action::Migrate { source } => {
                view.kind = UQA_MODEL_MIGRATE;
                view.source = (*source).into();
            }
        }
        view
    }
}

#[repr(C)]
pub struct UQAModelResponse {
    kind: u32,
    records: *const UQAModelRecord,
    record_count: usize,
    more: u8,
}

type Configuration = unsafe extern "C" fn(*const UQAModelDefinition, *mut c_void) -> UQAStatus;
type ValidateRecord = unsafe extern "C" fn(
    *const UQAModelDefinition,
    u32,
    *const UQAModelRecord,
    *mut c_void,
) -> UQAStatus;
type Begin = unsafe extern "C" fn(*const UQAModelCall, *mut c_void, *mut *mut c_void) -> UQAStatus;
type Resume = unsafe extern "C" fn(
    *mut UQAModelStep<'_>,
    *const UQAModelResponse,
    *mut c_void,
    *mut c_void,
) -> UQAStatus;

#[repr(C)]
pub struct UQAExtensionModel {
    id: u32,
    configuration: Option<Configuration>,
    record: Option<ValidateRecord>,
    begin: Option<Begin>,
    resume: Option<Resume>,
    destroy: Option<DestroyState>,
    optimizer: *const UQAModelOptimizer,
}

struct Model {
    data: SharedData,
    configuration: Configuration,
    record: ValidateRecord,
    begin: Begin,
    resume: Resume,
    destroy: DestroyState,
    optimizer: Option<Optimizer>,
}

impl UQAExtensionModel {
    pub(super) unsafe fn bind(
        &self,
        deployment: Deployment,
        data: &SharedData,
        memory: &MemoryBudget,
    ) -> boundary::Result<Deployment> {
        let optimizer = if self.optimizer.is_null() {
            None
        } else {
            Some(boundary::input(self.optimizer)?.bind(data, memory)?)
        };
        let model = Model {
            data: data.clone(),
            configuration: required(self.configuration)?,
            record: required(self.record)?,
            begin: required(self.begin)?,
            resume: required(self.resume)?,
            destroy: required(self.destroy)?,
            optimizer,
        };
        deployment
            .with_model(ModelExportKey(id(self.id)?), model)
            .map_err(|e| registration_error(&e))
    }
}

fn error(error: &UQAError) -> ModelError {
    ModelError::Callback(error.message().to_owned())
}

fn invoke(callbacks: &Callbacks<'_>, run: impl FnOnce() -> UQAStatus) -> ModelResult<()> {
    match callbacks.invoke(run) {
        UQA_OK => Ok(()),
        UQA_ERROR_INVALID_ARGUMENT => Err(ModelError::Invalid("C model")),
        _ => Err(ModelError::Callback(message(callbacks))),
    }
}

impl ModelImplementation for Model {
    fn optimizer(&self) -> Option<&dyn ModelOptimizer> {
        self.optimizer
            .as_ref()
            .map(|optimizer| optimizer as &dyn ModelOptimizer)
    }
    fn validate_configuration(
        &self,
        definition: Definition<'_>,
        control: &ModelControl,
    ) -> ModelResult<()> {
        let definition = definition.into();
        invoke(&Callbacks::detached(control.memory())?, || unsafe {
            (self.configuration)(&raw const definition, self.data.pointer)
        })
    }
    fn validate_record(
        &self,
        definition: Definition<'_>,
        section: &Section,
        key: &[u8],
        value: &[u8],
        control: &ModelControl,
    ) -> ModelResult<()> {
        let definition = definition.into();
        let record = UQAModelRecord {
            key: key.into(),
            value: value.into(),
        };
        invoke(&Callbacks::detached(control.memory())?, || unsafe {
            (self.record)(
                &raw const definition,
                section.id.0.get(),
                &raw const record,
                self.data.pointer,
            )
        })
    }
    fn begin(
        &self,
        call: ModelCall<'_>,
        control: &ModelControl,
    ) -> ModelResult<Box<dyn Invocation>> {
        let memory = control.memory();
        let arguments = Arguments::new(
            call.arguments.iter().map(ModelArgument::Known),
            control.production(),
            memory,
        )
        .map_err(|e| error(&e))?;
        let view = UQAModelCall::view(&call, &arguments, control);
        let resource =
            Resource::prepare(None, memory, &self.data, self.destroy, size_of::<Frame>())
                .map_err(|e| error(&e))?;
        let mut frame = boundary::boxed(Frame {
            resource,
            resume: self.resume,
            output: None,
        })
        .map_err(|e| error(&e))?;
        let mut pointer = std::ptr::null_mut();
        invoke(&Callbacks::detached(memory)?, || unsafe {
            (self.begin)(&raw const view, self.data.pointer, &raw mut pointer)
        })?;
        frame.resource.created(pointer);
        Ok(frame)
    }
}

struct Frame {
    resource: Resource,
    resume: Resume,
    output: Option<Output>,
}

impl Invocation for Frame {
    fn resume(
        &mut self,
        response: HostResponse<'_>,
        control: &ModelControl,
    ) -> ModelResult<Effect<'_>> {
        self.output = None;
        let mut records = BudgetedVec::new(control.memory());
        let (kind, more) = match response {
            HostResponse::Begin => (UQA_MODEL_BEGIN, false),
            HostResponse::Page(page) => {
                for record in page.records() {
                    control.check()?;
                    records.push(UQAModelRecord::from(record))?;
                }
                (UQA_MODEL_PAGE, page.has_more())
            }
            HostResponse::Staged => (UQA_MODEL_STAGED, false),
            HostResponse::Consumed => (UQA_MODEL_CONSUMED, false),
        };
        let view = UQAModelResponse {
            kind,
            records: records.as_ptr(),
            record_count: records.len(),
            more: u8::from(more),
        };
        let state = self
            .resource
            .pointer()
            .map_err(|e| ModelError::Callback(e.to_string()))?;
        let callbacks = Callbacks::detached(control.memory())?;
        let mut step = UQAModelStep::new(&callbacks, control);
        invoke(&callbacks, || unsafe {
            (self.resume)(
                &raw mut step,
                &raw const view,
                state,
                self.resource.data.pointer,
            )
        })?;
        let output = step.finish()?;
        if matches!(output, Output::Complete(_)) {
            self.resource
                .close()
                .map_err(|e| ModelError::Callback(e.to_string()))?;
        }
        self.output.insert(output).effect(control)
    }
}
