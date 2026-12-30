//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The host owns the suspended language frame. The only authority to resume
//! or retire it stays in one non-cloneable Execution invocation.
use super::{
    effects::Output,
    transport,
    values::{Arguments, Slots, Text},
    ExtensionHost, Model,
};
use crate::catalog::extensions::runtime::models::{
    Action, Definition, Effect, HostResponse, Invocation, ModelCall, ModelControl, ModelError,
    ModelImplementation, ModelResult, Page, Projection,
};
use serde::{ser::SerializeSeq, Serialize, Serializer};
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};
use uqa_core::memory::{MemoryReservation, Produced};
use uqa_sql::catalog::extensions::models::{
    AccessProposal, ModelExportKey, ModelFormatID, ModelLimits, ModelOptimizer, OperationID,
    Section, SectionID,
};

#[derive(Serialize)]
struct Shape<'a> {
    format: ModelFormatID,
    configuration: &'a str,
}
impl<'a> From<Definition<'a>> for Shape<'a> {
    fn from(value: Definition<'a>) -> Self {
        Self {
            format: value.format.id,
            configuration: value.configuration.get(),
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Command<'a> {
    Create,
    Apply {
        operation: OperationID,
    },
    Scan {
        operation: OperationID,
        access: AccessProposal<'a>,
        documents: bool,
    },
    Migrate {
        source: Shape<'a>,
    },
}

#[derive(Serialize)]
#[serde(tag = "hook", rename_all = "snake_case")]
enum Request<'a> {
    Configuration {
        export: ModelExportKey,
        definition: Shape<'a>,
    },
    Record {
        export: ModelExportKey,
        definition: Shape<'a>,
        section: SectionID,
        key: &'a [u8],
        value: &'a [u8],
    },
    Begin {
        export: ModelExportKey,
        token: Text<u64>,
        definition: Shape<'a>,
        command: Command<'a>,
        arguments: &'a Arguments<'a>,
        limits: ModelLimits,
    },
    Resume {
        token: Text<u64>,
        response: Response<'a>,
    },
    Close {
        token: Text<u64>,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Response<'a> {
    Page { records: Records<'a>, more: bool },
    Staged,
    Consumed,
}
struct Records<'a>(&'a Page);
impl Serialize for Records<'_> {
    fn serialize<S: Serializer>(&self, output: S) -> Result<S::Ok, S::Error> {
        let records = self.0.records();
        let mut seq = output.serialize_seq(Some(records.len()))?;
        for record in records {
            seq.serialize_element(&(record.key(), record.value()))?;
        }
        seq.end()
    }
}

fn next_token() -> ModelResult<u64> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    uqa_core::atomic::try_update_u64(&NEXT, Ordering::Relaxed, Ordering::Relaxed, |token| {
        token.checked_add(1)
    })
    .map_err(|_| ModelError::Limit("host invocation identities"))
}

impl Model {
    fn validate(&self, request: &Request<'_>, control: &ModelControl) -> ModelResult<()> {
        let production = control.production();
        let reply = transport::call(self.host.as_ref(), request, production)?;
        transport::parse::<()>(transport::result(&reply, production)?)?;
        Ok(())
    }
}

impl ModelImplementation for Model {
    fn optimizer(&self) -> Option<&dyn ModelOptimizer> {
        self.hooks
            .optimizer
            .as_ref()
            .map(|_| self as &dyn ModelOptimizer)
    }
    fn validate_configuration(
        &self,
        definition: Definition<'_>,
        control: &ModelControl,
    ) -> ModelResult<()> {
        self.validate(
            &Request::Configuration {
                export: self.hooks.id,
                definition: definition.into(),
            },
            control,
        )
    }
    fn validate_record(
        &self,
        definition: Definition<'_>,
        section: &Section,
        key: &[u8],
        value: &[u8],
        control: &ModelControl,
    ) -> ModelResult<()> {
        self.validate(
            &Request::Record {
                export: self.hooks.id,
                definition: definition.into(),
                section: section.id,
                key,
                value,
            },
            control,
        )
    }
    fn begin(
        &self,
        call: ModelCall<'_>,
        control: &ModelControl,
    ) -> ModelResult<Box<dyn Invocation>> {
        let token = next_token()?;
        let (command, fields) = match call.action {
            Action::Create => (Command::Create, &[][..]),
            Action::Apply { operation } => (
                Command::Apply {
                    operation: operation.id,
                },
                operation.arguments.as_slice(),
            ),
            Action::Scan {
                operation,
                access,
                projection,
                ..
            } => (
                Command::Scan {
                    operation: operation.id,
                    access,
                    documents: projection == Projection::Documents,
                },
                operation.arguments.as_slice(),
            ),
            Action::Migrate { source } => (
                Command::Migrate {
                    source: source.into(),
                },
                &[][..],
            ),
        };
        let production = control.production();
        let arguments = Arguments::new(fields, Slots::Execution(call.arguments), production);
        let request = arguments.encode(
            &Request::Begin {
                export: self.hooks.id,
                token: Text(token),
                definition: call.definition.into(),
                command,
                arguments: &arguments,
                limits: control.limits(),
            },
            production,
        )?;
        let memory = control.memory().reserve(size_of::<Frame>())?;
        Ok(Box::new(Frame {
            host: Arc::clone(&self.host),
            token,
            state: State::Pending(request),
            _memory: memory,
        }))
    }
}

enum State {
    Pending(Produced<String>),
    Active(Option<Output>),
    Finished(Output),
}

struct Frame {
    host: Arc<dyn ExtensionHost>,
    token: u64,
    state: State,
    _memory: MemoryReservation,
}

impl Frame {
    fn advance(
        &mut self,
        response: HostResponse<'_>,
        control: &ModelControl,
    ) -> ModelResult<Produced<String>> {
        let production = control.production();
        match std::mem::replace(&mut self.state, State::Active(None)) {
            State::Pending(request) if matches!(response, HostResponse::Begin) => {
                Ok(transport::invoke(self.host.as_ref(), request, production)?)
            }
            State::Active(Some(_)) => {
                let response = match response {
                    HostResponse::Page(page) => Response::Page {
                        records: Records(page),
                        more: page.has_more(),
                    },
                    HostResponse::Staged => Response::Staged,
                    HostResponse::Consumed => Response::Consumed,
                    HostResponse::Begin => {
                        return Err(ModelError::Protocol("repeated model begin"))
                    }
                };
                Ok(transport::call(
                    self.host.as_ref(),
                    &Request::Resume {
                        token: Text(self.token),
                        response,
                    },
                    production,
                )?)
            }
            state => {
                self.state = state;
                Err(ModelError::Protocol("stale model invocation"))
            }
        }
    }
}
impl Invocation for Frame {
    fn resume(
        &mut self,
        response: HostResponse<'_>,
        control: &ModelControl,
    ) -> ModelResult<Effect<'_>> {
        let reply = self.advance(response, control)?;
        let result = transport::result(&reply, control.production())?;
        let output = Output::decode(result, control)?;
        self.state = if matches!(output, Output::Complete(_)) {
            State::Finished(output)
        } else {
            State::Active(Some(output))
        };
        match &self.state {
            State::Finished(output) | State::Active(Some(output)) => output.effect(control),
            _ => unreachable!("invocation has produced an effect"),
        }
    }
}
impl Drop for Frame {
    fn drop(&mut self) {
        if matches!(self.state, State::Active(_)) {
            // Cleanup cannot drive another effect and must still work after
            // cancellation or exhaustion of the command's allocation budget.
            let _ = catch_unwind(AssertUnwindSafe(|| {
                if let Ok(request) = serde_json::to_string(&Request::Close {
                    token: Text(self.token),
                }) {
                    let _ = self.host.dispatch(
                        request,
                        r#"{"ok":null}"#.len(),
                        uqa_core::memory::ProductionControl::uncontrolled(),
                    );
                }
            }));
        }
    }
}
