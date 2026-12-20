//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Admit the request as it is serialized and retain the reply while any
//! borrowed token is in use. Variable-length sequences are decoded one item
//! at a time into caller-owned, charged buffers.
use super::{
    super::{models::ModelError, TypeError},
    ExtensionHost,
};
use serde::{
    de::{SeqAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use serde_json::value::RawValue;
use std::{fmt, io};
use uqa_core::{
    json::JSONReadError,
    memory::{MemoryError, Produced, ProductionControl, ProductionVec},
    ValueRetentionError,
};
use uqa_sql::SQLError;

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error(transparent)]
    Resource(#[from] ValueRetentionError),
    #[error("invalid extension callback response")]
    Protocol,
    #[error("extension rejected the input")]
    Invalid,
    #[error("division by zero")]
    DivisionByZero,
    #[error("numeric value out of range")]
    NumericOutOfRange,
    #[error("{0}")]
    Callback(String),
}

impl From<MemoryError> for Error {
    fn from(error: MemoryError) -> Self {
        Self::Resource(error.into())
    }
}
impl From<JSONReadError> for Error {
    fn from(error: JSONReadError) -> Self {
        match error {
            JSONReadError::Memory(error) => error.into(),
            JSONReadError::Cancelled(error) => Self::Resource(error.into()),
            JSONReadError::InvalidJson | JSONReadError::Malformed { .. } => Self::Protocol,
        }
    }
}
impl From<Error> for TypeError {
    fn from(error: Error) -> Self {
        match error {
            Error::Resource(error) => error.into(),
            Error::Invalid => Self::Invalid("host codec"),
            Error::DivisionByZero => Self::DivisionByZero,
            Error::NumericOutOfRange => Self::NumericOutOfRange,
            Error::Callback(message) => Self::Callback(message),
            Error::Protocol => Self::Callback(error.to_string()),
        }
    }
}
impl From<Error> for ModelError {
    fn from(error: Error) -> Self {
        match error {
            Error::Resource(error) => error.into(),
            Error::Invalid => Self::Invalid("host model"),
            Error::Callback(message) => Self::Callback(message),
            other => Self::Callback(other.to_string()),
        }
    }
}
impl From<Error> for SQLError {
    fn from(error: Error) -> Self {
        ModelError::from(error).into()
    }
}
pub(super) type Result<T> = std::result::Result<T, Error>;

struct Writer<'a> {
    bytes: ProductionVec<'a, u8>,
    failed: Option<ValueRetentionError>,
}

impl io::Write for Writer<'_> {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        if let Err(error) = self.bytes.extend_from_slice(input) {
            self.failed = Some(error);
            return Err(io::Error::other("could not admit callback request"));
        }
        Ok(input.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn encode(
    request: &impl Serialize,
    control: ProductionControl<'_>,
) -> Result<Produced<String>> {
    let mut writer = Writer {
        bytes: ProductionVec::new(control),
        failed: None,
    };
    let encoded = serde_json::to_writer(&mut writer, request);
    if let Some(error) = writer.failed {
        return Err(error.into());
    }
    encoded.map_err(|_| Error::Protocol)?;
    let (bytes, memory) = writer.bytes.finish()?.into_parts();
    Ok(control.finish(
        String::from_utf8(bytes).map_err(|_| Error::Protocol)?,
        memory,
    )?)
}

pub(super) fn invoke(
    host: &dyn ExtensionHost,
    request: Produced<String>,
    control: ProductionControl<'_>,
) -> Result<Produced<String>> {
    control.check()?;
    let (text, _lease) = request.into_parts();
    let maximum = control
        .budget()
        .map_or(usize::MAX, uqa_core::memory::MemoryBudget::available);
    let reply = host.dispatch(text, maximum, control);
    control.check()?;
    let reply = reply.map_err(Error::Callback)?;
    let memory = control.reserve(reply.capacity())?;
    Ok(control.finish(reply, memory)?)
}

pub(super) fn call(
    host: &dyn ExtensionHost,
    request: &impl Serialize,
    control: ProductionControl<'_>,
) -> Result<Produced<String>> {
    invoke(host, encode(request, control)?, control)
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reply<'a> {
    #[serde(borrow)]
    Ok(&'a RawValue),
    Invalid,
    DivisionByZero,
    NumericOutOfRange,
    Error(#[serde(borrow)] &'a RawValue),
}

pub(super) fn result<'a>(text: &'a str, control: ProductionControl<'_>) -> Result<&'a RawValue> {
    control.check()?;
    match serde_json::from_str(text).map_err(|_| Error::Protocol)? {
        Reply::Ok(value) => Ok(value),
        Reply::Invalid => Err(Error::Invalid),
        Reply::DivisionByZero => Err(Error::DivisionByZero),
        Reply::NumericOutOfRange => Err(Error::NumericOutOfRange),
        Reply::Error(message) => {
            let message = uqa_core::json::decode_json_string_with_control(message.get(), &control)?;
            Err(Error::Callback(message.into_parts().0))
        }
    }
}

pub(super) fn parse<'a, T: Deserialize<'a>>(token: &'a RawValue) -> Result<T> {
    serde_json::from_str(token.get()).map_err(|_| Error::Protocol)
}

pub(super) fn sequence<'de, E: From<Error>>(
    token: &'de RawValue,
    mut visit: impl FnMut(&'de RawValue) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    struct Items<F>(F);
    impl<'de, E, F> Visitor<'de> for Items<F>
    where
        F: FnMut(&'de RawValue) -> std::result::Result<(), E>,
    {
        type Value = std::result::Result<(), E>;
        fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
            out.write_str("an array")
        }
        fn visit_seq<A: SeqAccess<'de>>(
            mut self,
            mut items: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            while let Some(item) = items.next_element()? {
                if let Err(error) = (self.0)(item) {
                    return Ok(Err(error));
                }
            }
            Ok(Ok(()))
        }
    }
    let mut failure = None;
    let mut reader = serde_json::Deserializer::from_str(token.get());
    let parsed = (&mut reader).deserialize_seq(Items(|item| {
        visit(item).map_err(|error| {
            failure = Some(error);
        })
    }));
    if let Some(error) = failure {
        return Err(error);
    }
    parsed
        .map_err(|_| Error::Protocol)?
        .map_err(|()| Error::Protocol)?;
    reader.end().map_err(|_| Error::Protocol)?;
    Ok(())
}

pub(super) fn bytes(token: &RawValue, control: ProductionControl<'_>) -> Result<Produced<Vec<u8>>> {
    let mut output = ProductionVec::new(control);
    sequence::<Error>(token, |byte| {
        output.push_copy(parse(byte)?)?;
        Ok(())
    })?;
    Ok(output.finish()?)
}
