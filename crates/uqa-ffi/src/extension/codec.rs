//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Adapt the selected storage identity and the engine's bounded codec writers.
// Registered function pointers stay live with their shared user data.
#![allow(unsafe_code)]

use super::{id, registration_error, required, submit};
use crate::{
    abi::{
        UQABytesView, UQAStatus, UQAStringView, UQA_ERROR_INVALID_ARGUMENT, UQA_ERROR_RANGE,
        UQA_ERROR_SQL, UQA_OK,
    },
    boundary,
    callback::Callbacks,
    error::UQAError,
    udf::SharedData,
};
use std::ffi::{c_char, c_void};
use uqa_engine::extensions::{
    ByteOutput, Deployment, ExtensionValue, StorageIdentity, TextOutput, TypeCodec, TypeContext,
    TypeError, TypeExportKey, TypeImplementation, TypeResult,
};

#[repr(C)]
#[derive(Default)]
pub struct UQAExtensionIdentity {
    database: [u8; 16],
    object_id: [u8; 16],
    format: u32,
}
impl From<StorageIdentity> for UQAExtensionIdentity {
    fn from(identity: StorageIdentity) -> Self {
        Self {
            database: identity.ty.database().as_bytes(),
            object_id: identity.ty.object(),
            format: identity.format.get(),
        }
    }
}

#[repr(C)]
#[derive(Default)]
pub struct UQAExtensionValueView {
    identity: UQAExtensionIdentity,
    payload: UQABytesView,
}
impl From<&ExtensionValue> for UQAExtensionValueView {
    fn from(value: &ExtensionValue) -> Self {
        Self {
            identity: value.identity().into(),
            payload: value.payload().into(),
        }
    }
}

#[repr(C)]
pub struct UQAExtensionTypeContext {
    identity: UQAExtensionIdentity,
    typmod: i32,
    has_typmod: u8,
}
impl From<&TypeContext<'_>> for UQAExtensionTypeContext {
    fn from(context: &TypeContext<'_>) -> Self {
        Self {
            identity: context.storage.into(),
            typmod: context.typmod.unwrap_or_default(),
            has_typmod: u8::from(context.typmod.is_some()),
        }
    }
}

enum Writer<'a> {
    Binary(&'a mut ByteOutput),
    Text(&'a mut TextOutput),
}

pub struct UQAExtensionWriter<'a> {
    callbacks: &'a Callbacks<'a>,
    writer: Writer<'a>,
    failure: Option<TypeError>,
}
impl UQAExtensionWriter<'_> {
    fn write(
        &mut self,
        operation: impl FnOnce(&mut Writer<'_>) -> boundary::Result<TypeResult<()>>,
    ) -> boundary::Result<UQAStatus> {
        submit(self.callbacks, || {
            operation(&mut self.writer)?.map_err(|error| {
                let failure = UQAError::display(UQA_ERROR_SQL, &error);
                self.failure = Some(error);
                failure
            })
        })
    }
}

ffi_fn!(uqa_extension_writer_write_bytes(
    writer: *mut UQAExtensionWriter<'_>,
    data: *const u8,
    size: usize,
) {
    boundary::input_mut(writer)?.write(|output| match output {
        Writer::Binary(out) => Ok(out.write(boundary::span(data, size)?)),
        Writer::Text(_) => Err(UQAError::invalid("text output requires UTF-8")),
    })
});

macro_rules! write_text {
    ($api:ident, $read:ident $(, $size:ident)?) => {
        ffi_fn!($api(writer: *mut UQAExtensionWriter<'_>, text: *const c_char $(, $size: usize)?) {
            boundary::input_mut(writer)?.write(|output| match output {
                Writer::Text(out) => Ok(out.write(boundary::$read(text $(, $size)?)?)),
                Writer::Binary(_) => Err(UQAError::invalid("binary output requires bytes")),
            })
        });
    };
}
write_text!(uqa_extension_writer_write_text, text);
write_text!(uqa_extension_writer_write_text_n, required_text_n, size);

type Validate =
    unsafe extern "C" fn(*const UQAExtensionTypeContext, UQABytesView, *mut c_void) -> UQAStatus;
type Convert<I> = unsafe extern "C" fn(
    *const UQAExtensionTypeContext,
    I,
    *mut UQAExtensionWriter<'_>,
    *mut c_void,
) -> UQAStatus;

#[repr(C)]
pub struct UQAExtensionType {
    id: u32,
    validate: Option<Validate>,
    input: Option<Convert<UQAStringView>>,
    output: Option<Convert<UQABytesView>>,
    receive: Option<Convert<UQABytesView>>,
    send: Option<Convert<UQABytesView>>,
}

impl UQAExtensionType {
    pub(super) fn bind(
        &self,
        deployment: Deployment,
        data: &SharedData,
    ) -> boundary::Result<Deployment> {
        let codec = Codec {
            data: data.clone(),
            validate: required(self.validate)?,
            input: required(self.input)?,
            output: required(self.output)?,
        };
        let mut implementation = TypeImplementation::new(codec.clone());
        if let Some(receive) = self.receive {
            let decoder = codec.clone();
            implementation = implementation.with_receive(move |ctx, input, out| {
                decoder.convert(ctx, receive, input.into(), Writer::Binary(out))
            });
        }
        if let Some(send) = self.send {
            implementation = implementation.with_send(move |ctx, input, out| {
                codec.convert(ctx, send, input.into(), Writer::Binary(out))
            });
        }
        deployment
            .with_type(TypeExportKey(id(self.id)?), implementation)
            .map_err(|e| registration_error(&e))
    }
}

#[derive(Clone)]
struct Codec {
    data: SharedData,
    validate: Validate,
    input: Convert<UQAStringView>,
    output: Convert<UQABytesView>,
}

fn finish(callbacks: &Callbacks<'_>, status: UQAStatus) -> TypeResult<()> {
    if let Some(error) = callbacks.failure.get().and_then(super::resource_error) {
        return Err(error.into());
    }
    match status {
        UQA_OK => Ok(()),
        UQA_ERROR_INVALID_ARGUMENT => Err(TypeError::Rejected(super::message(callbacks))),
        UQA_ERROR_RANGE => Err(TypeError::NumericOutOfRange),
        _ => Err(TypeError::Callback(super::message(callbacks))),
    }
}

impl Codec {
    fn convert<I>(
        &self,
        ctx: &TypeContext<'_>,
        hook: Convert<I>,
        input: I,
        writer: Writer<'_>,
    ) -> TypeResult<()> {
        let callbacks = Callbacks::detached(ctx.memory)?;
        let context = ctx.into();
        let mut output = UQAExtensionWriter {
            callbacks: &callbacks,
            writer,
            failure: None,
        };
        let status = callbacks.invoke(|| unsafe {
            hook(
                &raw const context,
                input,
                &raw mut output,
                self.data.pointer,
            )
        });
        if let Some(error) = output.failure {
            return Err(error);
        }
        finish(&callbacks, status)
    }
}

impl TypeCodec for Codec {
    fn validate(&self, ctx: &TypeContext<'_>, bytes: &[u8]) -> TypeResult<()> {
        let callbacks = Callbacks::detached(ctx.memory)?;
        let context = ctx.into();
        let status = callbacks.invoke(|| unsafe {
            (self.validate)(&raw const context, bytes.into(), self.data.pointer)
        });
        finish(&callbacks, status)
    }
    fn input(&self, ctx: &TypeContext<'_>, text: &str, out: &mut ByteOutput) -> TypeResult<()> {
        self.convert(ctx, self.input, text.into(), Writer::Binary(out))
    }
    fn output(&self, ctx: &TypeContext<'_>, bytes: &[u8], out: &mut TextOutput) -> TypeResult<()> {
        self.convert(ctx, self.output, bytes.into(), Writer::Text(out))
    }
}
