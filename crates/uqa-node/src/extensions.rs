//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Process-local deployments share the SQL callback thread boundary.
use super::{
    callbacks::{CallbackArguments, JSFunction},
    input::runtime_error,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use uqa_core::Value;
use uqa_engine::{
    extensions::{bridge::ExtensionHost, ExtensionRegistryBuilder},
    DatabaseStartup,
};

struct Dispatcher(JSFunction<String>);

impl ExtensionHost for Dispatcher {
    fn dispatch(
        &self,
        request: String,
        maximum: usize,
        control: uqa_core::memory::ProductionControl<'_>,
    ) -> std::result::Result<String, String> {
        let limit = i64::try_from(maximum).map_err(|_| "extension result allowance exceeds i64")?;
        let reply = self
            .0
            .call_owned(vec![Value::Str(request), Value::Int(limit)], control)?;
        if reply.len() > maximum {
            return Err("extension reply exceeds available memory".into());
        }
        Ok(reply)
    }
}

#[napi(object, object_to_js = false)]
pub struct Deployment<'env> {
    pub registration: String,
    pub artifact: Uint8Array,
    #[napi(ts_type = "(request: string, maximum: number) => string")]
    pub dispatch: Function<'env, CallbackArguments, String>,
}

#[napi]
pub struct ExtensionRegistry {
    inner: uqa_engine::extensions::ExtensionRegistry,
}
#[napi]
impl ExtensionRegistry {
    #[napi(constructor)]
    pub fn new(packages: Vec<Deployment<'_>>) -> Result<Self> {
        let mut builder = ExtensionRegistryBuilder::default();
        for package in packages {
            let host = Dispatcher(JSFunction::new(package.dispatch)?);
            builder = builder
                .register_host(&package.registration, &package.artifact, host)
                .map_err(runtime_error)?;
        }
        Ok(Self {
            inner: builder.seal().map_err(runtime_error)?,
        })
    }
}

pub(super) fn startup(registry: Option<&ExtensionRegistry>) -> DatabaseStartup {
    let settings = DatabaseStartup::default();
    match registry {
        Some(registry) => settings.with_extensions(registry.inner.clone()),
        None => settings,
    }
}

#[napi]
pub struct ExtensionValue {
    pub(super) inner: uqa_engine::extensions::ExtensionValue,
}

#[napi]
impl ExtensionValue {
    #[napi(getter)]
    pub fn database(&self) -> Buffer {
        self.inner
            .identity()
            .ty
            .database()
            .as_bytes()
            .to_vec()
            .into()
    }
    #[napi(getter)]
    pub fn object_id(&self) -> Buffer {
        self.inner.identity().ty.object().to_vec().into()
    }
    #[napi(getter)]
    pub fn format(&self) -> u32 {
        self.inner.identity().format.get()
    }
    #[napi(getter)]
    pub fn payload(&self) -> Buffer {
        self.inner.payload().to_vec().into()
    }
}

#[napi]
pub const PACKAGE_PROTOCOL: u16 = uqa_engine::extensions::PACKAGE_PROTOCOL;
