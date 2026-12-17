//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Process-local deployment. Catalog snapshots pin callbacks for their whole
//! lifetime. The immutable descriptor view alone is passed to SQL binding.

pub mod bridge;
mod codec;
mod declared;
mod functions;
pub mod models;
pub use codec::{
    ByteOutput, OutputError, TextOutput, TypeCodec, TypeContext, TypeError, TypeImplementation,
    TypeRequest, TypeResult, TypeRuntime,
};
pub use declared::TypeIOContext;
use models::{ModelImplementation, ModelRuntime};
use uqa_sql::catalog::extensions::models::ModelExportKey;

use std::{collections::BTreeMap, ops::Deref, sync::Arc};
use uqa_core::extensions::ExtensionTypeIdentity;
use uqa_sql::catalog::extensions::{
    self as sql, PackageError, PackageManifest, RegistryLimits, TypeExportKey, PACKAGE_PROTOCOL,
};

/// A host attests a specific executable against the logical package contract.
/// The artifact hash never enters a logical catalog or an on-disk frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArtifactIdentity {
    pub protocol: u16,
    pub contract: [u8; 32],
    pub artifact: [u8; 32],
}

impl ArtifactIdentity {
    /// Hash the loaded artifact independently from its declared package contract.
    pub fn from_bytes(contract: [u8; 32], artifact: &[u8]) -> Self {
        use sha2::{Digest, Sha256};
        Self {
            protocol: PACKAGE_PROTOCOL,
            contract,
            artifact: Sha256::digest(artifact).into(),
        }
    }
}

#[derive(Debug)]
pub struct Deployment {
    package: String,
    identity: ArtifactIdentity,
    types: BTreeMap<TypeExportKey, TypeImplementation>,
    models: BTreeMap<ModelExportKey, Arc<dyn ModelImplementation>>,
}

impl Deployment {
    pub fn new(package: impl Into<String>, identity: ArtifactIdentity) -> Self {
        Self {
            package: package.into(),
            identity,
            types: BTreeMap::new(),
            models: BTreeMap::new(),
        }
    }

    pub fn with_type(
        mut self,
        key: TypeExportKey,
        implementation: TypeImplementation,
    ) -> Result<Self, PackageError> {
        if self.types.insert(key, implementation).is_some() {
            return Err(PackageError::Duplicate(
                "type implementation",
                key.0.to_string(),
            ));
        }
        Ok(self)
    }

    pub fn with_model(
        mut self,
        key: ModelExportKey,
        implementation: impl ModelImplementation + 'static,
    ) -> Result<Self, PackageError> {
        if self.models.insert(key, Arc::new(implementation)).is_some() {
            return Err(PackageError::Duplicate(
                "model implementation",
                key.0.to_string(),
            ));
        }
        Ok(self)
    }

    fn check_contract(&self, extension: &sql::RegisteredExtension) -> Result<(), PackageError> {
        if self.identity.contract != extension.package().digest {
            return Err(PackageError::Digest(self.package.clone()));
        }
        Ok(())
    }

    fn validate(&self, registry: &sql::ExtensionRegistry) -> Result<(), PackageError> {
        if self.types.is_empty() && self.models.is_empty() {
            return Err(PackageError::Invalid(
                "empty deployment",
                self.package.clone(),
            ));
        }
        for (id, implementation) in &self.types {
            let export = registry.type_export(&self.package, *id).ok_or_else(|| {
                PackageError::Missing("type export", format!("{}:{}", self.package, id.0))
            })?;
            self.check_contract(export.extension)?;
            implementation.validate(export.descriptor)?;
        }
        for id in self.models.keys() {
            let export = registry.model_export(&self.package, *id).ok_or_else(|| {
                PackageError::Missing("model export", format!("{}:{}", self.package, id.0))
            })?;
            self.check_contract(export.extension)?;
        }
        Ok(())
    }
}

/// Both maps are frozen together. Keeping an owned registry alive pins all
/// of the corresponding callbacks independently of the builder and client.
#[derive(Clone, Debug, Default)]
pub struct ExtensionRegistry {
    descriptors: sql::ExtensionRegistry,
    deployments: Arc<BTreeMap<String, Deployment>>,
}

impl Deref for ExtensionRegistry {
    type Target = sql::ExtensionRegistry;
    fn deref(&self) -> &Self::Target {
        &self.descriptors
    }
}

impl ExtensionRegistry {
    pub fn artifact(&self, package: &str) -> Option<ArtifactIdentity> {
        self.deployments.get(package).map(|entry| entry.identity)
    }

    pub fn model_runtime(
        &self,
        package: &str,
        key: ModelExportKey,
    ) -> Result<ModelRuntime<'_>, PackageError> {
        let export = self
            .descriptors
            .model_export(package, key)
            .ok_or_else(|| PackageError::Missing("model export", format!("{package}:{}", key.0)))?;
        let implementation = self
            .deployments
            .get(package)
            .and_then(|d| d.models.get(&key))
            .ok_or_else(|| {
                PackageError::Missing("model implementation", format!("{package}:{}", key.0))
            })?;
        Ok(ModelRuntime::new(
            export.descriptor,
            implementation.as_ref(),
        ))
    }

    pub fn type_runtime(
        &self,
        package: &str,
        key: TypeExportKey,
        ty: ExtensionTypeIdentity,
    ) -> Result<TypeRuntime<'_>, PackageError> {
        let descriptor = self
            .descriptors
            .type_export(package, key)
            .ok_or_else(|| PackageError::Missing("type export", format!("{package}:{}", key.0)))?
            .descriptor;
        let implementation = self
            .deployments
            .get(package)
            .and_then(|d| d.types.get(&key))
            .ok_or_else(|| {
                PackageError::Missing("type implementation", format!("{package}:{}", key.0))
            })?;
        Ok(TypeRuntime::new(ty, descriptor, implementation))
    }
}

#[derive(Default)]
pub struct ExtensionRegistryBuilder {
    descriptors: sql::ExtensionRegistryBuilder,
    deployments: BTreeMap<String, Deployment>,
}

impl ExtensionRegistryBuilder {
    pub fn with_limits(limits: RegistryLimits) -> Self {
        Self {
            descriptors: sql::ExtensionRegistryBuilder::with_limits(limits),
            ..Self::default()
        }
    }
    pub fn register_json(
        self,
        input: &[u8],
        expected: Option<[u8; 32]>,
    ) -> Result<Self, PackageError> {
        self.register_json_package(input, expected)
            .map(|(registry, _)| registry)
    }

    /// Select the contract for a native deployment from the validated descriptor.
    pub fn register_json_package(
        mut self,
        input: &[u8],
        expected: Option<[u8; 32]>,
    ) -> Result<(Self, Arc<sql::PackageIdentity>), PackageError> {
        let (descriptors, identity) = self.descriptors.register_json_package(input, expected)?;
        self.descriptors = descriptors;
        Ok((self, identity))
    }
    pub fn register(self, package: PackageManifest) -> Result<Self, PackageError> {
        self.register_verified(package, None)
    }
    pub fn register_verified(
        mut self,
        package: PackageManifest,
        expected: Option<[u8; 32]>,
    ) -> Result<Self, PackageError> {
        self.descriptors = self.descriptors.register_verified(package, expected)?;
        Ok(self)
    }
    pub fn deploy(mut self, deployment: Deployment) -> Result<Self, PackageError> {
        if deployment.identity.protocol != PACKAGE_PROTOCOL {
            return Err(PackageError::Protocol(deployment.identity.protocol));
        }
        let key = deployment.package.clone();
        if self.deployments.insert(key.clone(), deployment).is_some() {
            return Err(PackageError::Duplicate("deployment", key));
        }
        Ok(self)
    }
    pub fn seal(self) -> Result<ExtensionRegistry, PackageError> {
        let descriptors = self.descriptors.seal()?;
        for deployment in self.deployments.values() {
            deployment.validate(&descriptors)?;
        }
        let registry = ExtensionRegistry {
            descriptors,
            deployments: Arc::new(self.deployments),
        };
        for export in registry.type_exports() {
            let package = &export.extension.package().key;
            let key = export.descriptor.id;
            if !registry
                .deployments
                .get(package)
                .is_some_and(|d| d.types.contains_key(&key))
            {
                return Err(PackageError::Missing(
                    "type implementation",
                    format!("{package}:{}", key.0),
                ));
            }
        }
        for export in registry.model_exports() {
            registry.model_runtime(&export.extension.package().key, export.descriptor.id)?;
        }
        Ok(registry)
    }
}

#[cfg(test)]
mod tests;
