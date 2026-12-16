//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Pure type callbacks receive just one input and the selected layout.
use super::{
    super::{ByteOutput, TextOutput, TypeCodec, TypeContext, TypeImplementation, TypeResult},
    transport, ExtensionHost, TypeExportKey, TypeHooks,
};
use serde::Serialize;
use std::{num::NonZeroU32, sync::Arc};

#[derive(Serialize)]
#[serde(tag = "hook", rename_all = "snake_case")]
enum Operation<'a> {
    Validate { bytes: &'a [u8] },
    Input { text: &'a str },
    Output { bytes: &'a [u8] },
    Receive { bytes: &'a [u8] },
    Send { bytes: &'a [u8] },
}

#[derive(Serialize)]
struct Request<'a> {
    export: TypeExportKey,
    format: NonZeroU32,
    typmod: Option<i32>,
    #[serde(flatten)]
    operation: Operation<'a>,
}

#[derive(Clone)]
struct Codec {
    id: TypeExportKey,
    host: Arc<dyn ExtensionHost>,
}
pub(super) fn implementation(
    hooks: TypeHooks,
    host: &Arc<dyn ExtensionHost>,
) -> TypeImplementation {
    let codec = Codec {
        id: hooks.id,
        host: Arc::clone(host),
    };
    let mut implementation = TypeImplementation::new(codec.clone());
    if hooks.receive {
        let receive = codec.clone();
        implementation = implementation.with_receive(move |ctx, bytes, out| {
            receive.write(ctx, Operation::Receive { bytes }, out)
        });
    }
    if hooks.send {
        implementation = implementation
            .with_send(move |ctx, bytes, out| codec.write(ctx, Operation::Send { bytes }, out));
    }
    implementation
}

impl Codec {
    fn call(
        &self,
        context: &TypeContext<'_>,
        operation: Operation<'_>,
    ) -> transport::Result<uqa_core::memory::Produced<String>> {
        transport::call(
            self.host.as_ref(),
            &Request {
                export: self.id,
                format: context.storage.format,
                typmod: context.typmod,
                operation,
            },
            context.production(),
        )
    }
    fn write(
        &self,
        context: &TypeContext<'_>,
        operation: Operation<'_>,
        out: &mut ByteOutput,
    ) -> TypeResult<()> {
        let reply = self.call(context, operation)?;
        let result = transport::result(&reply, context.production())?;
        out.write(&transport::bytes(result, context.production())?)
    }
}

impl TypeCodec for Codec {
    fn validate(&self, context: &TypeContext<'_>, bytes: &[u8]) -> TypeResult<()> {
        let reply = self.call(context, Operation::Validate { bytes })?;
        transport::parse::<()>(transport::result(&reply, context.production())?)?;
        Ok(())
    }

    fn input(&self, context: &TypeContext<'_>, text: &str, out: &mut ByteOutput) -> TypeResult<()> {
        self.write(context, Operation::Input { text }, out)
    }

    fn output(
        &self,
        context: &TypeContext<'_>,
        bytes: &[u8],
        out: &mut TextOutput,
    ) -> TypeResult<()> {
        let reply = self.call(context, Operation::Output { bytes })?;
        let text = transport::result(&reply, context.production())?;
        let output =
            uqa_core::json::decode_json_string_with_control(text.get(), &context.production())
                .map_err(transport::Error::from)?;
        out.write(&output)
    }
}
