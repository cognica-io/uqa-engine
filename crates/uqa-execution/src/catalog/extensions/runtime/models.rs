//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! An invocation owns a single continuation. Only Execution interprets effects.
//! Package code sees bounded data, never a provider or a transaction handle.

mod driver;
mod effects;
mod page;
mod records;
mod types;
pub use records::{EvaluatedBatch, RecordSource, RecordTarget};
pub use types::ModelOutputType;

pub use driver::{ModelCursor, ModelHost, ModelStep, OutputBatch};
pub use effects::{Change, Effect, HostResponse, Read, Selection};
pub use page::{Page, PageWriter, Record};
use serde_json::value::RawValue;
use std::{
    fmt,
    panic::{catch_unwind, AssertUnwindSafe},
};
use uqa_core::{
    memory::{MemoryBudget, MemoryError, ProductionControl},
    CancellationToken, QueryCancelled, Value, ValueRetentionError,
};
use uqa_sql::{
    catalog::extensions::models::{
        AccessPath, AccessProposal, ModelExport, ModelField, ModelFormat, ModelFormatID,
        ModelLimits, ModelOperation, ModelOptimizer, OperationEffect, OperationID, Section,
        SectionID, SectionKind,
    },
    SQLError,
};

pub type ModelResult<T> = Result<T, ModelError>;

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error(transparent)]
    Cancelled(#[from] QueryCancelled),
    #[error("invalid model input: {0}")]
    Invalid(&'static str),
    /// A host rejected an input and supplied its own diagnostic.
    #[error("invalid model input: {0}")]
    Rejected(String),
    #[error("invalid stored model record: {0}")]
    Corrupt(&'static str),
    #[error("invalid model effect: {0}")]
    Protocol(&'static str),
    #[error("model limit exceeded: {0}")]
    Limit(&'static str),
    #[error(transparent)]
    Codec(#[from] super::TypeError),
    #[error("model callback failed: {0}")]
    Callback(String),
    #[error("model callback panicked")]
    Panic,
}

impl From<ValueRetentionError> for ModelError {
    fn from(error: ValueRetentionError) -> Self {
        match error {
            ValueRetentionError::Memory(error) => Self::Memory(error),
            ValueRetentionError::Cancelled(error) => Self::Cancelled(error),
            ValueRetentionError::Malformed { kind, .. } => Self::Invalid(kind),
        }
    }
}

impl From<ModelError> for SQLError {
    fn from(error: ModelError) -> Self {
        let state = match error {
            ModelError::Memory(error) => return error.into(),
            ModelError::Cancelled(error) => return error.into(),
            ModelError::Codec(error) => {
                return error.into_sql(uqa_sql::catalog::extensions::TypeFunction::Output)
            }
            ModelError::Invalid(_) | ModelError::Rejected(_) => "22023",
            ModelError::Corrupt(_) => "XX001",
            ModelError::Limit(_) => "54000",
            ModelError::Panic | ModelError::Protocol(_) | ModelError::Callback(_) => "XX000",
        };
        Self::Routine {
            sqlstate: state.into(),
            message: error.to_string(),
        }
    }
}

fn size(n: u32) -> ModelResult<usize> {
    usize::try_from(n).map_err(|_| ModelError::Limit("address space"))
}

pub struct ModelControl {
    outputs: uqa_core::memory::BudgetedVec<ModelOutputType>,
    memory: MemoryBudget,
    cancellation: CancellationToken,
    limits: ModelLimits,
}

impl ModelControl {
    fn new(
        memory: &MemoryBudget,
        cancellation: &CancellationToken,
        limits: ModelLimits,
    ) -> ModelResult<Self> {
        cancellation.check()?;
        let memory = memory.child(size(limits.invocation_bytes.get())?);
        Ok(Self {
            outputs: uqa_core::memory::BudgetedVec::new(&memory),
            memory,
            cancellation: cancellation.clone(),
            limits,
        })
    }
    pub fn memory(&self) -> &MemoryBudget {
        &self.memory
    }
    pub(super) fn cancellation(&self) -> &CancellationToken {
        &self.cancellation
    }
    pub fn limits(&self) -> ModelLimits {
        self.limits
    }
    pub fn check(&self) -> ModelResult<()> {
        self.cancellation.check()?;
        Ok(())
    }
    pub fn production(&self) -> ProductionControl<'_> {
        ProductionControl::new(&self.memory, &self.cancellation, &self.cancellation)
    }
    fn invoke<T>(&self, call: impl FnOnce() -> ModelResult<T>) -> ModelResult<T> {
        self.check()?;
        let output = catch_unwind(AssertUnwindSafe(call)).map_err(|_| ModelError::Panic)??;
        self.check()?;
        Ok(output)
    }
}

/// Raw configuration belongs to the statement or catalog snapshot. A callback
/// must charge any decoded state it keeps across a yield to the invocation.
#[derive(Clone, Copy)]
pub struct Definition<'a> {
    pub format: &'a ModelFormat,
    pub configuration: &'a RawValue,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Projection {
    Rows,
    Documents,
}

#[derive(Clone, Copy)]
pub enum Request<'a> {
    Create,
    Scan {
        operation: OperationID,
        access: AccessProposal<'a>,
        projection: Projection,
        arguments: &'a [Value],
    },
    Apply {
        operation: OperationID,
        arguments: &'a [Value],
    },
    Migrate {
        from: ModelFormatID,
        configuration: &'a RawValue,
    },
}

#[derive(Clone, Copy)]
pub enum Action<'a> {
    Create,
    Scan {
        operation: &'a ModelOperation,
        path: &'a AccessPath,
        access: AccessProposal<'a>,
        projection: Projection,
    },
    Apply {
        operation: &'a ModelOperation,
    },
    Migrate {
        source: Definition<'a>,
    },
}

pub struct ModelCall<'a> {
    pub definition: Definition<'a>,
    pub action: Action<'a>,
    pub arguments: &'a [Value],
}

pub trait ModelImplementation: Send + Sync {
    fn optimizer(&self) -> Option<&dyn ModelOptimizer> {
        None
    }

    fn validate_configuration(
        &self,
        definition: Definition<'_>,
        control: &ModelControl,
    ) -> ModelResult<()>;
    fn validate_record(
        &self,
        definition: Definition<'_>,
        section: &Section,
        key: &[u8],
        value: &[u8],
        control: &ModelControl,
    ) -> ModelResult<()>;
    fn begin(
        &self,
        call: ModelCall<'_>,
        control: &ModelControl,
    ) -> ModelResult<Box<dyn Invocation>>;
}

impl fmt::Debug for dyn ModelImplementation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ModelImplementation")
    }
}

/// The borrowed effect expires before the next resume. Response pages may be
/// observed during the call only, so a read cannot retain a storage guard.
pub trait Invocation: Send {
    fn resume(
        &mut self,
        response: HostResponse<'_>,
        control: &ModelControl,
    ) -> ModelResult<Effect<'_>>;
}

#[derive(Clone, Copy)]
pub struct ModelRuntime<'a> {
    pub descriptor: &'a ModelExport,
    implementation: &'a dyn ModelImplementation,
}

impl<'a> ModelRuntime<'a> {
    pub(super) fn new(
        descriptor: &'a ModelExport,
        implementation: &'a dyn ModelImplementation,
    ) -> Self {
        Self {
            descriptor,
            implementation,
        }
    }

    pub(crate) fn optimizer(self) -> Result<Option<&'a dyn ModelOptimizer>, SQLError> {
        catch_unwind(AssertUnwindSafe(|| self.implementation.optimizer()))
            .map_err(|_| SQLError::Internal("model optimizer registration panicked".into()))
    }

    /// Validate a creation or restored configuration without beginning an invocation.
    pub fn validate_configuration(
        self,
        format: ModelFormatID,
        configuration: &'a RawValue,
        memory: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> ModelResult<()> {
        let control = ModelControl::new(memory, cancellation, self.descriptor.limits)?;
        self.definition(format, configuration, &control).map(|_| ())
    }
    fn definition(
        self,
        format: ModelFormatID,
        configuration: &'a RawValue,
        control: &ModelControl,
    ) -> ModelResult<Definition<'a>> {
        if configuration.get().len() > size(control.limits.configuration_bytes.get())? {
            return Err(ModelError::Limit("configuration bytes"));
        }
        let format = self
            .descriptor
            .format(format)
            .ok_or(ModelError::Invalid("unknown model format"))?;
        let definition = Definition {
            format,
            configuration,
        };
        control.invoke(|| {
            self.implementation
                .validate_configuration(definition, control)
        })?;
        Ok(definition)
    }
}

#[cfg(test)]
mod tests;
