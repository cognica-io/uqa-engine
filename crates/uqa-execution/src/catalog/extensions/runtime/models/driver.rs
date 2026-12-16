//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Only the owner of the statement can supply the host. The continuation has
//! no handle to it. Completing the cursor returns the still-private host to
//! its caller. Failure or early drop instead discards the invocation.

use super::{
    effects::BatchLimit, Action, Change, Definition, Effect, HostResponse, Invocation, ModelCall,
    ModelControl, ModelError, ModelField, ModelFormatID, ModelOperation, ModelResult, ModelRuntime,
    OperationEffect, OperationID, Page, PageWriter, Projection, Read, Request,
};
use serde_json::value::RawValue;
use uqa_core::{
    memory::{BudgetedVec, MemoryBudget, Produced},
    CancellationToken, DocId, Value,
};
use uqa_sql::SQLError;

type Result<T> = std::result::Result<T, SQLError>;

/// Read and stage use the same participant and snapshot throughout. The
/// host's drop boundary releases unpublished writes and retains read evidence.
pub trait ModelHost {
    /// Return a codec binding when the host supports building model outputs
    /// from encoded payloads. Native values always pass through [`Self::check_value`].
    fn output_type(
        &self,
        _key: uqa_sql::catalog::extensions::TypeExportKey,
        _control: &ModelControl,
    ) -> Result<Option<super::ModelOutputType>> {
        Ok(None)
    }

    fn check_value(&self, field: &ModelField, value: &Value, control: &ModelControl) -> Result<()>;
    fn read(&mut self, request: Read<'_>, page: &mut PageWriter<'_>) -> Result<()>;
    fn stage(&mut self, batch: super::EvaluatedBatch<'_>) -> Result<()>;
}

pub struct ModelCursor<'a, H> {
    invocation: Box<dyn Invocation>,
    runtime: ModelRuntime<'a>,
    definition: Definition<'a>,
    action: Action<'a>,
    control: ModelControl,
    steps: u32,
    rows: u64,
    last_document: Option<DocId>,
    host: H,
}

#[derive(Debug)]
pub struct OutputBatch {
    cells: BudgetedVec<Produced<Value>>,
    width: usize,
}

impl OutputBatch {
    pub(crate) fn into_cells(self) -> (BudgetedVec<Produced<Value>>, usize) {
        (self.cells, self.width)
    }

    pub fn rows(&self) -> impl ExactSizeIterator<Item = &[Produced<Value>]> {
        self.cells.chunks_exact(self.width)
    }
}

pub enum ModelStep<'a, H> {
    Documents {
        batch: BudgetedVec<DocId>,
        cursor: ModelCursor<'a, H>,
    },
    Rows {
        batch: OutputBatch,
        cursor: ModelCursor<'a, H>,
    },
    Complete {
        host: H,
        result: Option<Produced<Value>>,
    },
}

fn operation(definition: Definition<'_>, id: OperationID) -> ModelResult<&ModelOperation> {
    definition
        .format
        .operation(id)
        .ok_or(ModelError::Invalid("unknown model operation"))
}

fn check_value(
    host: &impl ModelHost,
    field: &ModelField,
    value: &Value,
    control: &ModelControl,
) -> Result<()> {
    control.check()?;
    if matches!(value, Value::Null) {
        if !field.nullable {
            return Err(ModelError::Invalid("unexpected null field").into());
        }
        return Ok(());
    }
    host.check_value(field, value, control)
}

fn check_arguments(
    host: &impl ModelHost,
    operation: &ModelOperation,
    arguments: &[Value],
    control: &ModelControl,
) -> Result<()> {
    if operation.arguments.len() != arguments.len() {
        return Err(ModelError::Invalid("argument count").into());
    }
    for (field, value) in operation.arguments.iter().zip(arguments) {
        check_value(host, field, value, control)?;
    }
    Ok(())
}

impl<'a> ModelRuntime<'a> {
    fn select(
        self,
        definition: Definition<'a>,
        request: Request<'a>,
        host: &impl ModelHost,
        control: &ModelControl,
    ) -> Result<ModelCall<'a>> {
        let (action, arguments) = match request {
            Request::Create => (Action::Create, &[][..]),
            Request::Scan {
                operation: id,
                access,
                projection,
                arguments,
            } => {
                let op = operation(definition, id)?;
                let OperationEffect::Scan { paths, .. } = &op.effect else {
                    return Err(ModelError::Invalid("command in row source").into());
                };
                if projection == Projection::Documents && op.documents.is_none() {
                    return Err(ModelError::Invalid("undeclared document projection").into());
                }
                let path = paths
                    .iter()
                    .find(|candidate| candidate.id == access.path)
                    .ok_or(ModelError::Invalid("unknown access path"))?;
                check_arguments(host, op, arguments, control)?;
                (
                    Action::Scan {
                        operation: op,
                        path,
                        access,
                        projection,
                    },
                    arguments,
                )
            }
            Request::Apply {
                operation: id,
                arguments,
            } => {
                let op = operation(definition, id)?;
                if !matches!(op.effect, OperationEffect::Command { .. }) {
                    return Err(ModelError::Invalid("scan in command").into());
                }
                check_arguments(host, op, arguments, control)?;
                (Action::Apply { operation: op }, arguments)
            }
            Request::Migrate {
                from,
                configuration,
            } => {
                self.descriptor
                    .migration(from, definition.format.id)
                    .ok_or(ModelError::Invalid("undeclared migration"))?;
                let source = self.definition(from, configuration, control)?;
                (Action::Migrate { source }, &[][..])
            }
        };
        Ok(ModelCall {
            definition,
            action,
            arguments,
        })
    }

    pub fn begin<H: ModelHost>(
        self,
        format: ModelFormatID,
        configuration: &'a RawValue,
        request: Request<'a>,
        host: H,
        memory: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<ModelCursor<'a, H>> {
        let mut control = ModelControl::new(memory, cancellation, self.descriptor.limits)?;
        let definition = self.definition(format, configuration, &control)?;
        let call = self.select(definition, request, &host, &control)?;
        let action = call.action;
        control.bind_outputs(action, &host)?;
        let invocation = control.invoke(|| self.implementation.begin(call, &control))?;
        Ok(ModelCursor {
            invocation,
            runtime: self,
            definition,
            action,
            steps: control.limits.steps.get(),
            rows: 0,
            last_document: None,
            control,
            host,
        })
    }
}

enum Resume {
    Begin,
    Page(Page),
    Staged,
    Consumed,
}

impl Resume {
    fn response(&self) -> HostResponse<'_> {
        match self {
            Self::Begin => HostResponse::Begin,
            Self::Page(page) => HostResponse::Page(page),
            Self::Staged => HostResponse::Staged,
            Self::Consumed => HostResponse::Consumed,
        }
    }
}

struct Boundary<'a, H> {
    runtime: ModelRuntime<'a>,
    definition: Definition<'a>,
    action: Action<'a>,
    control: &'a ModelControl,
    host: &'a mut H,
}

impl<H: ModelHost> Boundary<'_, H> {
    fn read(&mut self, request: Read<'_>) -> Result<Page> {
        let definition = match self.action {
            Action::Migrate { source } => source,
            _ => self.definition,
        };
        let section = request.validate(definition, self.action, self.control)?;
        let mut writer = PageWriter::new(self.control, request, section)?;
        self.host.read(request, &mut writer)?;
        let page = writer.finish();
        for record in page.records() {
            self.control.invoke(|| {
                self.runtime.implementation.validate_record(
                    definition,
                    section,
                    record.key(),
                    record.value(),
                    self.control,
                )
            })?;
        }
        Ok(page)
    }

    fn stage(&mut self, changes: &[Change<'_>]) -> Result<()> {
        if matches!(self.action, Action::Scan { .. }) {
            return Err(ModelError::Protocol("write during scan").into());
        }
        let mut bytes = BatchLimit::new(changes.len(), self.control)?;
        let mut edits = BudgetedVec::new(self.control.memory());
        for change in changes {
            self.control.check()?;
            let (section, edit) = change.check(self.definition, &mut bytes)?;
            if let uqa_storage::model_records::ModelEdit::Replace {
                replacement: Some(value),
                ..
            } = edit.edit
            {
                self.control.invoke(|| {
                    self.runtime.implementation.validate_record(
                        self.definition,
                        section,
                        edit.key,
                        value,
                        self.control,
                    )
                })?;
            }
            edits.push(edit)?;
        }
        self.host.stage(super::EvaluatedBatch {
            edits: &edits,
            control: self.control,
        })
    }

    fn copy(
        &self,
        field: &ModelField,
        value: &Value,
        bytes: &mut BatchLimit,
    ) -> Result<Produced<Value>> {
        check_value(self.host, field, value, self.control)?;
        let production = self.control.production();
        bytes.charge(size_of::<Value>())?;
        bytes.charge(
            value
                .retained_payload_bytes_with_control(&production)
                .map_err(ModelError::from)?,
        )?;
        Ok(production.copy_value(value).map_err(ModelError::from)?)
    }

    fn check_count(
        &self,
        count: usize,
        rows: &mut u64,
        maximum_rows: Option<u64>,
    ) -> Result<BatchLimit> {
        let bytes = BatchLimit::new(count, self.control)?;
        *rows = rows
            .checked_add(u64::try_from(count).map_err(|_| ModelError::Limit("row count"))?)
            .ok_or(ModelError::Limit("row count"))?;
        if maximum_rows.is_some_and(|maximum| *rows > maximum) {
            return Err(ModelError::Protocol("access path cardinality").into());
        }
        Ok(bytes)
    }

    fn documents(
        &self,
        values: &[DocId],
        rows: &mut u64,
        previous: &mut Option<DocId>,
    ) -> Result<BudgetedVec<DocId>> {
        let Action::Scan {
            projection: Projection::Documents,
            path,
            ..
        } = self.action
        else {
            return Err(ModelError::Protocol("unexpected document output").into());
        };
        let mut bytes = self.check_count(values.len(), rows, path.maximum_rows)?;
        bytes.charge(std::mem::size_of_val(values))?;
        for id in values {
            self.control.check()?;
            if previous.is_some_and(|last| last >= *id) {
                return Err(ModelError::Protocol(
                    "document identities must be strictly increasing",
                )
                .into());
            }
            *previous = Some(*id);
        }
        let mut result = BudgetedVec::new(&self.control.memory);
        result.extend_from_slice(values)?;
        Ok(result)
    }

    fn batch(&self, values: &[Value], rows: &mut u64) -> Result<OutputBatch> {
        let Action::Scan {
            operation,
            path,
            projection: Projection::Rows,
            ..
        } = self.action
        else {
            return Err(ModelError::Protocol("unexpected row output").into());
        };
        let OperationEffect::Scan { columns, .. } = &operation.effect else {
            return Err(ModelError::Protocol("invalid row schema").into());
        };
        let width = columns.len();
        if !values.len().is_multiple_of(width) {
            return Err(ModelError::Protocol("incomplete row").into());
        }
        let count = values.len() / width;
        let mut bytes = self.check_count(count, rows, path.maximum_rows)?;
        let mut cells = BudgetedVec::new(&self.control.memory);
        for (value, field) in values.iter().zip(columns.iter().cycle()) {
            cells.push(self.copy(field, value, &mut bytes)?)?;
        }
        Ok(OutputBatch { cells, width })
    }

    fn complete(&self, output: Option<&Value>) -> Result<Option<Produced<Value>>> {
        if let Action::Apply { operation, .. } = self.action {
            let OperationEffect::Command { result } = &operation.effect else {
                return Err(ModelError::Protocol("invalid result schema").into());
            };
            let value = output.ok_or(ModelError::Protocol("missing command result"))?;
            return self
                .copy(result, value, &mut BatchLimit::new(1, self.control)?)
                .map(Some);
        }
        if output.is_some() {
            return Err(ModelError::Protocol("unexpected command result").into());
        }
        Ok(None)
    }
}

impl<'a, H: ModelHost> ModelCursor<'a, H> {
    /// Consume one linear continuation. An error cannot leave a resumable
    /// command, and an old continuation cannot be used after yielding a batch.
    pub fn advance(mut self) -> Result<ModelStep<'a, H>> {
        let mut resume = if self.steps == self.control.limits.steps.get() {
            Resume::Begin
        } else {
            Resume::Consumed
        };
        loop {
            self.steps = self
                .steps
                .checked_sub(1)
                .ok_or(ModelError::Limit("invocation steps"))?;
            let effect = self
                .control
                .invoke(|| self.invocation.resume(resume.response(), &self.control))?;
            drop(resume);
            let mut boundary = Boundary {
                runtime: self.runtime,
                definition: self.definition,
                action: self.action,
                control: &self.control,
                host: &mut self.host,
            };
            resume = match effect {
                Effect::Read(request) => Resume::Page(boundary.read(request)?),
                Effect::Stage(changes) => {
                    boundary.stage(&changes)?;
                    Resume::Staged
                }
                Effect::Documents(values) => {
                    let batch =
                        boundary.documents(values, &mut self.rows, &mut self.last_document)?;
                    self.control.check()?;
                    return Ok(ModelStep::Documents {
                        batch,
                        cursor: self,
                    });
                }
                Effect::Rows(values) => {
                    let batch = boundary.batch(values, &mut self.rows)?;
                    self.control.check()?;
                    return Ok(ModelStep::Rows {
                        batch,
                        cursor: self,
                    });
                }
                Effect::Complete(output) => {
                    let result = boundary.complete(output)?;
                    self.control.check()?;
                    return Ok(ModelStep::Complete {
                        host: self.host,
                        result,
                    });
                }
            };
        }
    }
}
