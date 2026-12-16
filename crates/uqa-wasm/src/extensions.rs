//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Host package callbacks and the typed value envelope of an initialized module.
use super::{callbacks, req_str, BASE64, JSON};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use uqa_core::catalog_identity::DatabaseId;
use uqa_engine::{
    extensions::{
        bridge::ExtensionHost, ExtensionRegistryBuilder, ExtensionTypeIdentity, ExtensionValue,
        StorageIdentity,
    },
    DatabaseStartup, Engine,
};

struct Dispatcher(u32);

impl ExtensionHost for Dispatcher {
    fn dispatch(
        &self,
        request: String,
        maximum: usize,
        _control: uqa_core::memory::ProductionControl<'_>,
    ) -> Result<String, String> {
        callbacks::dispatch(self.0, request, maximum)
    }
}

pub(super) fn startup(args: &JSON) -> Result<DatabaseStartup, String> {
    let startup = DatabaseStartup::default();
    let Some(packages) = args.get("extensions") else {
        return Ok(startup);
    };
    let mut builder = ExtensionRegistryBuilder::default();
    for package in packages.as_array().ok_or("expected an array of packages")? {
        let host = Dispatcher(callbacks::callback_id(package)?);
        let bytes = BASE64
            .decode(req_str(package, "artifact")?)
            .map_err(|err| err.to_string())?;
        builder = builder
            .register_host(req_str(package, "registration")?, &bytes, host)
            .map_err(|err| err.to_string())?;
    }
    Ok(startup.with_extensions(builder.seal().map_err(|err| err.to_string())?))
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Envelope {
    database: [u8; 16],
    object_id: [u8; 16],
    format: NonZeroU32,
    payload: String,
}

impl From<&ExtensionValue> for Envelope {
    fn from(value: &ExtensionValue) -> Self {
        let identity = value.identity();
        Self {
            database: identity.ty.database().as_bytes(),
            object_id: identity.ty.object(),
            format: identity.format,
            payload: BASE64.encode(value.payload()),
        }
    }
}

impl Envelope {
    pub(super) fn decode(engine: &Engine, value: &JSON) -> Result<ExtensionValue, String> {
        let Self {
            database,
            object_id,
            format,
            payload,
        } = Self::deserialize(value).map_err(|err| err.to_string())?;
        let ty = ExtensionTypeIdentity::new(DatabaseId::from_bytes(database), object_id)
            .map_err(|err| err.to_string())?;
        let bytes = BASE64.decode(payload).map_err(|err| err.to_string())?;
        engine
            .decode_extension(StorageIdentity { ty, format }, &bytes)
            .map_err(|err| err.to_string())
    }
}
