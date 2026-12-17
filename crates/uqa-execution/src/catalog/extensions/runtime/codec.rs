//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The typed host boundary. Each call owns its partial output. No catalog
//! writer, storage handle or transaction capability crosses this boundary.

mod output;
pub use output::{ByteOutput, OutputError, TextOutput};
use std::{
    fmt,
    num::NonZeroU32,
    panic::{catch_unwind, AssertUnwindSafe},
};
use uqa_core::{
    extensions::{
        EnvelopeError, ExtensionFrame, ExtensionTypeIdentity, ExtensionValue, StorageIdentity,
        StorageLayout,
    },
    memory::{BudgetedString, BudgetedVec, MemoryBudget, MemoryError, ProductionControl},
    CancellationToken, QueryCancelled, ValueRetentionError,
};
use uqa_sql::catalog::extensions::{PackageError, TypeExport, TypeFunction};

pub type TypeResult<T> = Result<T, TypeError>;

#[derive(Debug, thiserror::Error)]
pub enum TypeError {
    #[error(transparent)]
    Frame(EnvelopeError),
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error(transparent)]
    Cancelled(#[from] QueryCancelled),
    #[error(transparent)]
    Output(OutputError),
    #[error("invalid extension value: {0}")]
    Invalid(&'static str),
    /// A host rejected this value with a diagnostic supplied at runtime.
    #[error("invalid extension value: {0}")]
    Rejected(String),
    #[error("extension type has no {0:?} function")]
    Missing(TypeFunction),
    #[error("division by zero")]
    DivisionByZero,
    #[error("numeric value out of range")]
    NumericOutOfRange,
    #[error("extension type callback failed: {0}")]
    Callback(String),
    #[error("extension type callback panicked")]
    Panic,
}

impl TypeError {
    /// Report the error at the SQL operation that supplied the bytes. A
    /// malformed stored value and a rejected client literal have different
    /// diagnostics, even when the same validator detects both.
    pub fn into_sql(self, operation: TypeFunction) -> uqa_sql::SQLError {
        use uqa_sql::SQLError;
        let state = match self {
            Self::Memory(error) | Self::Output(OutputError::Memory(error)) => return error.into(),
            Self::Cancelled(error) => return error.into(),
            Self::Frame(EnvelopeError::Image(error)) => return error.into(),
            Self::Frame(_) => "XX001",
            Self::Invalid(_) | Self::Rejected(_) | Self::Output(OutputError::ZeroByte) => {
                match operation {
                    TypeFunction::Input => "22P02",
                    TypeFunction::Receive => "22P03",
                    TypeFunction::Output | TypeFunction::Send => "XX001",
                }
            }
            Self::DivisionByZero => "22012",
            Self::NumericOutOfRange => "22003",
            Self::Output(OutputError::Size(_)) => "54000",
            Self::Missing(_) => "42883",
            Self::Panic | Self::Callback(_) => "XX000",
        };
        SQLError::Routine {
            sqlstate: state.into(),
            message: self.to_string(),
        }
    }
}

impl From<EnvelopeError> for TypeError {
    fn from(error: EnvelopeError) -> Self {
        match error {
            EnvelopeError::Memory(error) => Self::Memory(error),
            EnvelopeError::Cancelled(error) => Self::Cancelled(error),
            EnvelopeError::Image(error) => error.into(),
            other => Self::Frame(other),
        }
    }
}

impl From<uqa_core::image_io::ImageIoError> for TypeError {
    fn from(error: uqa_core::image_io::ImageIoError) -> Self {
        use uqa_core::image_io::ImageIoError;
        match error {
            ImageIoError::Memory(error) => Self::Memory(error),
            ImageIoError::Cancelled(error) => Self::Cancelled(error),
            other => Self::Frame(EnvelopeError::Image(other)),
        }
    }
}

impl From<OutputError> for TypeError {
    fn from(error: OutputError) -> Self {
        match error {
            OutputError::Memory(error) => Self::Memory(error),
            other => Self::Output(other),
        }
    }
}

impl From<ValueRetentionError> for TypeError {
    fn from(error: ValueRetentionError) -> Self {
        match error {
            ValueRetentionError::Cancelled(error) => Self::Cancelled(error),
            ValueRetentionError::Memory(error) => Self::Memory(error),
            ValueRetentionError::Malformed { kind, .. } => Self::Invalid(kind),
        }
    }
}

/// The invoking statement supplies both allowances. Type modifiers refer to
/// the declared SQL target, independently of the physical storage format.
#[derive(Clone, Copy)]
pub struct TypeRequest<'a> {
    pub memory: &'a MemoryBudget,
    pub cancellation: &'a CancellationToken,
    pub typmod: Option<i32>,
}

pub struct TypeContext<'a> {
    pub storage: StorageIdentity,
    pub memory: &'a MemoryBudget,
    pub cancellation: &'a CancellationToken,
    pub typmod: Option<i32>,
}

impl TypeContext<'_> {
    pub fn production(&self) -> ProductionControl<'_> {
        ProductionControl::new(self.memory, self.cancellation, self.cancellation)
    }
}

/// Input produces a storage payload. The same validator checks fresh input,
/// received binary data, and values loaded from durable storage.
pub trait TypeCodec: Send + Sync {
    fn validate(&self, context: &TypeContext<'_>, bytes: &[u8]) -> TypeResult<()>;
    fn input(&self, context: &TypeContext<'_>, text: &str, out: &mut ByteOutput) -> TypeResult<()>;
    fn output(
        &self,
        context: &TypeContext<'_>,
        bytes: &[u8],
        out: &mut TextOutput,
    ) -> TypeResult<()>;
}

type BinaryHook = dyn Fn(&TypeContext<'_>, &[u8], &mut ByteOutput) -> TypeResult<()> + Send + Sync;

pub struct TypeImplementation {
    codec: Box<dyn TypeCodec>,
    receive: Option<Box<BinaryHook>>,
    send: Option<Box<BinaryHook>>,
}

impl fmt::Debug for TypeImplementation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TypeImplementation")
            .field("receive", &self.receive.is_some())
            .field("send", &self.send.is_some())
            .finish_non_exhaustive()
    }
}

impl TypeImplementation {
    pub fn new(codec: impl TypeCodec + 'static) -> Self {
        Self {
            codec: Box::new(codec),
            receive: None,
            send: None,
        }
    }
    pub fn with_receive(
        mut self,
        hook: impl Fn(&TypeContext<'_>, &[u8], &mut ByteOutput) -> TypeResult<()>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.receive = Some(Box::new(hook));
        self
    }
    pub fn with_send(
        mut self,
        hook: impl Fn(&TypeContext<'_>, &[u8], &mut ByteOutput) -> TypeResult<()>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.send = Some(Box::new(hook));
        self
    }
    pub(super) fn validate(&self, descriptor: &TypeExport) -> Result<(), PackageError> {
        if self.receive.is_some() != descriptor.io.receive.is_some()
            || self.send.is_some() != descriptor.io.send.is_some()
        {
            return Err(PackageError::Invalid(
                "type binary implementation",
                descriptor.id.0.to_string(),
            ));
        }
        Ok(())
    }
}

/// A codec bound to one database type incarnation. An SQL rename preserves
/// this identity and drop followed by creation allocates a different one.
pub struct TypeRuntime<'a> {
    ty: ExtensionTypeIdentity,
    descriptor: &'a TypeExport,
    implementation: &'a TypeImplementation,
}

fn size(limit: u32) -> TypeResult<usize> {
    Ok(usize::try_from(limit).map_err(|_| MemoryError::SizeOverflow)?)
}

impl<'a> TypeRuntime<'a> {
    pub(super) fn new(
        ty: ExtensionTypeIdentity,
        descriptor: &'a TypeExport,
        implementation: &'a TypeImplementation,
    ) -> Self {
        Self {
            ty,
            descriptor,
            implementation,
        }
    }

    pub fn layout(&self, format: NonZeroU32) -> Result<StorageLayout, EnvelopeError> {
        self.descriptor
            .layout(self.ty, format)
            .ok_or(EnvelopeError::UnsupportedFormat(format.get()))
    }

    fn invoke<T>(
        &self,
        request: TypeRequest<'_>,
        identity: StorageIdentity,
        action: impl FnOnce(&TypeContext<'_>, StorageLayout) -> TypeResult<T>,
    ) -> TypeResult<T> {
        request.cancellation.check()?;
        let layout = self.layout(identity.format)?;
        layout.check_identity(identity)?;
        let memory = request
            .memory
            .child(size(self.descriptor.limits.memory_bytes.get())?);
        let context = TypeContext {
            storage: identity,
            memory: &memory,
            cancellation: request.cancellation,
            typmod: request.typmod,
        };
        // All pending output lives inside the closure and is dropped on unwind.
        let result = catch_unwind(AssertUnwindSafe(|| action(&context, layout)))
            .map_err(|_| TypeError::Panic)??;
        request.cancellation.check()?;
        Ok(result)
    }

    fn validate(
        &self,
        context: &TypeContext<'_>,
        frame: ExtensionFrame,
    ) -> TypeResult<ExtensionValue> {
        frame.validate(context.cancellation, |_, bytes| {
            self.implementation.codec.validate(context, bytes)
        })
    }

    /// Resolve the stored revision under the already bound type. The same
    /// continuation accepts mixed readable versions in one input stream.
    pub async fn read_from(
        &self,
        request: TypeRequest<'_>,
        input: &mut uqa_core::image_io::AsyncImageInput<'_>,
    ) -> TypeResult<ExtensionValue> {
        let frame =
            ExtensionFrame::read_selected(input, |identity| self.layout(identity.format)).await?;
        self.decode(request, frame)
    }

    pub(super) fn read_tuple(
        &self,
        request: TypeRequest<'_>,
        bytes: &[u8],
    ) -> TypeResult<ExtensionValue> {
        let frame = ExtensionFrame::from_tuple(
            bytes,
            self.ty,
            |format| self.layout(format),
            request.memory,
            request.cancellation,
        )?;
        self.decode(request, frame)
    }

    pub fn decode(
        &self,
        request: TypeRequest<'_>,
        frame: ExtensionFrame,
    ) -> TypeResult<ExtensionValue> {
        self.invoke(request, frame.identity(), |ctx, layout| {
            layout.check_length(frame.payload().len())?;
            self.validate(ctx, frame)
        })
    }

    /// Admit the payload of a binary cast without calling text input or wire receive.
    pub(super) fn admit_payload(
        &self,
        request: TypeRequest<'_>,
        bytes: &[u8],
    ) -> TypeResult<ExtensionValue> {
        self.encode(request, |_, out| out.write(bytes))
    }

    fn encode(
        &self,
        request: TypeRequest<'_>,
        write: impl FnOnce(&TypeContext<'_>, &mut ByteOutput) -> TypeResult<()>,
    ) -> TypeResult<ExtensionValue> {
        self.encode_format(request, self.descriptor.writable, write)
    }

    pub(super) fn decode_payload(
        &self,
        request: TypeRequest<'_>,
        format: NonZeroU32,
        bytes: &[u8],
    ) -> TypeResult<ExtensionValue> {
        self.encode_format(request, format, |_, output| output.write(bytes))
    }

    fn encode_format(
        &self,
        request: TypeRequest<'_>,
        format: NonZeroU32,
        write: impl FnOnce(&TypeContext<'_>, &mut ByteOutput) -> TypeResult<()>,
    ) -> TypeResult<ExtensionValue> {
        let target = StorageIdentity {
            ty: self.ty,
            format,
        };
        self.invoke(request, target, |ctx, layout| {
            let mut output = ByteOutput::new(ctx.memory, layout.maximum_bytes);
            write(ctx, &mut output)?;
            let frame = ExtensionFrame::encoded(layout, output.finish()?)?;
            self.validate(ctx, frame)
        })
    }

    pub fn input(&self, request: TypeRequest<'_>, text: &str) -> TypeResult<ExtensionValue> {
        let max = size(self.descriptor.limits.text_bytes)?;
        if text.len() > max {
            return Err(OutputError::Size(max).into());
        }
        if text.contains('\0') {
            return Err(OutputError::ZeroByte.into());
        }
        self.encode(request, |ctx, out| {
            self.implementation.codec.input(ctx, text, out)
        })
    }

    fn binary_limit(&self, operation: TypeFunction) -> TypeResult<usize> {
        size(
            self.descriptor
                .limits
                .binary_bytes
                .ok_or(TypeError::Missing(operation))?,
        )
    }

    pub fn receive(&self, request: TypeRequest<'_>, data: &[u8]) -> TypeResult<ExtensionValue> {
        let receive = self
            .implementation
            .receive
            .as_ref()
            .ok_or(TypeError::Missing(TypeFunction::Receive))?;
        let max = self.binary_limit(TypeFunction::Receive)?;
        if data.len() > max {
            return Err(OutputError::Size(max).into());
        }
        self.encode(request, |ctx, out| receive(ctx, data, out))
    }

    fn observe<T>(
        &self,
        request: TypeRequest<'_>,
        value: &ExtensionValue,
        action: impl FnOnce(&TypeContext<'_>, &[u8]) -> TypeResult<T>,
    ) -> TypeResult<T> {
        self.invoke(request, value.identity(), |ctx, layout| {
            layout.check_length(value.payload().len())?;
            self.implementation.codec.validate(ctx, value.payload())?;
            ctx.cancellation.check()?;
            action(ctx, value.payload())
        })
    }

    pub fn output(
        &self,
        request: TypeRequest<'_>,
        value: &ExtensionValue,
    ) -> TypeResult<BudgetedString> {
        self.observe(request, value, |ctx, bytes| {
            let mut output = TextOutput::new(ctx.memory, size(self.descriptor.limits.text_bytes)?);
            self.implementation.codec.output(ctx, bytes, &mut output)?;
            output.finish()
        })
    }

    pub fn send(
        &self,
        request: TypeRequest<'_>,
        value: &ExtensionValue,
    ) -> TypeResult<BudgetedVec<u8>> {
        let send = self
            .implementation
            .send
            .as_ref()
            .ok_or(TypeError::Missing(TypeFunction::Send))?;
        let max = self.binary_limit(TypeFunction::Send)?;
        self.observe(request, value, |ctx, bytes| {
            let mut output = ByteOutput::new(ctx.memory, max);
            send(ctx, bytes, &mut output)?;
            output.finish()
        })
    }
}
