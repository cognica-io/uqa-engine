//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A single synchronous boundary for interpreter-owned extension packages.
//! The callback never receives a session, a provider, or a catalog handle.
//! Only the invocation owned by Execution can advance a suspended model.
mod codec;
mod effects;
mod invocation;
mod planning;
mod transport;
mod values;

/// Owned callback results shared by synchronous C callbacks and language
/// generators. Only the model driver can validate and execute their effects.
pub use effects::{Mutation, Output, Window};

use super::{
    sql, ArtifactIdentity, Deployment, ExtensionRegistryBuilder, PackageError, TypeExportKey,
};
use serde::Deserialize;
use std::{cell::Cell, sync::Arc};
use uqa_sql::catalog::extensions::models::ModelExportKey;

/// Implementations keep the owning interpreter and its dispatcher alive.
/// `request` belongs to a short-lived invocation. The dispatcher must reject
/// asynchronous results and may never return more than `maximum` UTF-8 bytes.
pub trait ExtensionHost: Send + Sync + 'static {
    fn dispatch(
        &self,
        request: String,
        maximum: usize,
        control: uqa_core::memory::ProductionControl<'_>,
    ) -> Result<String, String>;
}

thread_local! {
    static IN_CALLBACK: Cell<bool> = const { Cell::new(false) };
}

/// Check at the entry to the binding, before taking session locks or waiting
/// for a worker. A language callback runs on its interpreter's owner thread.
pub fn in_callback() -> bool {
    IN_CALLBACK.get()
}

struct Scope;
impl Drop for Scope {
    fn drop(&mut self) {
        IN_CALLBACK.set(false);
    }
}

/// Enter on the thread that actually executes user code, including when an
/// interpreter moves a request from an engine worker to its owning thread.
pub fn callback<T>(run: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    if IN_CALLBACK.replace(true) {
        return Err("recursive extension callback".into());
    }
    let _scope = Scope;
    run()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    manifest: sql::PackageManifest,
    expected_digest: Option<[u8; 32]>,
    #[serde(default)]
    types: Vec<TypeHooks>,
    #[serde(default)]
    models: Vec<ModelHooks>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TypeHooks {
    id: TypeExportKey,
    receive: bool,
    send: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelHooks {
    id: ModelExportKey,
    optimizer: Option<planning::Optimizer>,
}

struct Model {
    host: Arc<dyn ExtensionHost>,
    hooks: ModelHooks,
}

impl ExtensionRegistryBuilder {
    /// Register one portable manifest and bind only the callbacks supplied
    /// by the host. Binary signatures and missing exports are checked at seal.
    pub fn register_host(
        mut self,
        registration: &str,
        artifact: &[u8],
        host: impl ExtensionHost,
    ) -> Result<Self, PackageError> {
        if registration.len() > self.descriptors.remaining_limits().bytes {
            return Err(PackageError::Limit("host registration bytes"));
        }
        let Registration {
            manifest,
            expected_digest,
            types,
            models,
        } = serde_json::from_str(registration)?;
        let (descriptors, identity) = self
            .descriptors
            .register_package(manifest, expected_digest)?;
        self.descriptors = descriptors;
        if types.is_empty() && models.is_empty() {
            return Ok(self);
        }
        if artifact.is_empty() {
            return Err(PackageError::Invalid(
                "empty host artifact",
                identity.key.clone(),
            ));
        }
        let mut deployment = Deployment::new(
            &identity.key,
            ArtifactIdentity::from_bytes(identity.digest, artifact),
        );
        let host: Arc<dyn ExtensionHost> = Arc::new(host);
        for hooks in types {
            deployment = deployment.with_type(hooks.id, codec::implementation(hooks, &host))?;
        }
        for hooks in models {
            deployment = deployment.with_model(
                hooks.id,
                Model {
                    host: Arc::clone(&host),
                    hooks,
                },
            )?;
        }
        self.deploy(deployment)
    }
}
