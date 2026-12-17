//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Seal the entire package set before taking ownership of any callback.
//! The startup registry pins the deployments through sessions and restores.
// Each descriptor borrows C memory only during registry creation.
#![allow(unsafe_code)]

mod codec;
mod model;
mod planning;
mod step;
mod views;

pub use codec::*;
pub use model::*;
pub use planning::*;
pub use step::*;
pub use views::*;

use crate::{
    abi::{
        UQAStatus, UQA_DONE, UQA_ERROR_INTEGRITY, UQA_ERROR_INVALID_ARGUMENT, UQA_ERROR_LIMIT,
        UQA_OK,
    },
    boundary, callback,
    config::UQAConfig,
    error::UQAError,
    udf::{SharedData, UQAUserDataDestroyFn, UserData},
};
use std::{
    ffi::{c_char, c_void},
    num::NonZeroU32,
};
use uqa_core::memory::{BudgetedVec, MemoryBudget};
use uqa_engine::extensions::{
    ArtifactIdentity, Deployment, ExtensionRegistry, ExtensionRegistryBuilder, PackageError,
    RegistryLimits,
};

pub struct UQAExtensionRegistry(ExtensionRegistry);

#[repr(C)]
pub struct UQAExtensionPackage {
    manifest: *const c_char,
    manifest_size: usize,
    expected_digest: *const [u8; 32],
    artifact: *const u8,
    artifact_size: usize,
    types: *const UQAExtensionType,
    type_count: usize,
    models: *const UQAExtensionModel,
    model_count: usize,
    user_data: *mut c_void,
    destroy_user_data: Option<UQAUserDataDestroyFn>,
}

fn id(value: u32) -> boundary::Result<NonZeroU32> {
    NonZeroU32::new(value)
        .ok_or_else(|| UQAError::invalid("extension IDs and counts must be positive"))
}

fn required<T>(hook: Option<T>) -> boundary::Result<T> {
    hook.ok_or_else(|| UQAError::invalid("missing required extension callback"))
}

fn registration_error(error: &PackageError) -> UQAError {
    let status = match error {
        PackageError::Limit(_) => UQA_ERROR_LIMIT,
        PackageError::Digest(_) => UQA_ERROR_INTEGRITY,
        _ => UQA_ERROR_INVALID_ARGUMENT,
    };
    UQAError::display(status, error)
}

impl UQAExtensionPackage {
    unsafe fn register(
        &self,
        builder: ExtensionRegistryBuilder,
        memory: &MemoryBudget,
        owners: &mut BudgetedVec<SharedData>,
    ) -> boundary::Result<ExtensionRegistryBuilder> {
        let manifest = if self.manifest_size == 0 {
            boundary::text(self.manifest)?
        } else {
            boundary::required_text_n(self.manifest, self.manifest_size)?
        };
        let expected = self.expected_digest.as_ref().copied();
        let (builder, identity) = builder
            .register_json_package(manifest.as_bytes(), expected)
            .map_err(|e| registration_error(&e))?;
        let types = boundary::span(self.types, self.type_count)?;
        let models = boundary::span(self.models, self.model_count)?;
        let artifact = boundary::span(self.artifact, self.artifact_size)?;
        if types.is_empty() && models.is_empty() {
            if !artifact.is_empty() || !self.user_data.is_null() || self.destroy_user_data.is_some()
            {
                return Err(UQAError::invalid(
                    "SQL-only package has no executable hooks",
                ));
            }
            return Ok(builder);
        }
        if artifact.is_empty() {
            return Err(UQAError::invalid(
                "executable package requires artifact bytes",
            ));
        }
        let data = UserData::prepare(None, memory, self.user_data, self.destroy_user_data)?;
        let mut deployment = Deployment::new(
            &identity.key,
            ArtifactIdentity::from_bytes(identity.digest, artifact),
        );
        for ty in types {
            deployment = ty.bind(deployment, &data)?;
        }
        for model in models {
            deployment = model.bind(deployment, &data, memory)?;
        }
        owners.push(data)?;
        builder
            .deploy(deployment)
            .map_err(|e| registration_error(&e))
    }
}

ffi_fn!(uqa_extension_registry_create(
    packages: *const UQAExtensionPackage,
    count: usize,
    out: *mut *mut UQAExtensionRegistry,
) {
    let out = boundary::new_handle(out)?;
    callback::reject_reentry()?;
    let packages = boundary::span(packages, count)?;
    let limits = RegistryLimits::default();
    let memory = MemoryBudget::new(limits.bytes);
    let mut builder = ExtensionRegistryBuilder::with_limits(limits);
    let mut owners = BudgetedVec::new(&memory);
    for package in packages {
        builder = package.register(builder, &memory, &mut owners)?;
    }
    let registry = boundary::boxed(UQAExtensionRegistry(
        builder.seal().map_err(|e| registration_error(&e))?,
    ))?;
    for owner in owners.iter() {
        owner.publish();
    }
    *out = Box::into_raw(registry);
    Ok(UQA_OK)
});

ffi_fn!(uqa_extension_registry_destroy(registry: *mut *mut UQAExtensionRegistry) {
    callback::reject_reentry()?;
    boundary::release(registry)
});

ffi_fn!(uqa_config_set_extension_registry(config: *mut UQAConfig, registry: *mut UQAExtensionRegistry) {
    callback::reject_reentry()?;
    let registry = if registry.is_null() {
        None
    } else {
        Some(boundary::input(registry)?.0.clone())
    };
    boundary::input_mut(config)?.extensions = registry;
    Ok(UQA_OK)
});

ffi_fn!(uqa_config_get_extension_registry(config: *mut UQAConfig, out: *mut *mut UQAExtensionRegistry) {
    let out = boundary::new_handle(out)?;
    callback::reject_reentry()?;
    let Some(registry) = &boundary::input(config)?.extensions else {
        return Ok(UQA_DONE);
    };
    *out = Box::into_raw(boundary::boxed(UQAExtensionRegistry(registry.clone()))?);
    Ok(UQA_OK)
});

fn resource_error(error: &UQAError) -> Option<uqa_core::ValueRetentionError> {
    error
        .native()
        .and_then(uqa_sql::SQLError::native_resource_error)
        .or_else(|| {
            (error.status == crate::abi::UQA_ERROR_CANCELLED)
                .then(|| uqa_core::QueryCancelled::USER_REQUEST.into())
        })
}

fn message(callbacks: &callback::Callbacks<'_>) -> String {
    callbacks
        .failure
        .get()
        .map_or(
            "unexpected positive extension callback status",
            UQAError::message,
        )
        .to_owned()
}

/// Writers and effect sinks remember the first failure even if a callback
/// ignores a status and tries to submit a second, apparently valid result.
fn submit(
    callbacks: &callback::Callbacks<'_>,
    write: impl FnOnce() -> boundary::Result<()>,
) -> boundary::Result<UQAStatus> {
    callback::check_scope(&callbacks.failure)?;
    if callbacks.failure.get().is_none() {
        if let Err(error) = write() {
            callbacks.fail(error);
        }
    }
    if callbacks.failure.get().is_some() {
        Ok(crate::error::publish_retained(&callbacks.failure))
    } else {
        Ok(UQA_OK)
    }
}
