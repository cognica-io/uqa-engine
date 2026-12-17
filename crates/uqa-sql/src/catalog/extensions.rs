//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Immutable package declarations selected by a host before opening storage.
//! Registration never executes SQL and never creates a database object.

mod privileges;
pub use privileges::{CapturedInitialPrivileges, ExtensionPrivileges, InitialPrivileges};
mod installed;
mod instances;
mod procedures;
mod reports;
mod scans;
mod statistics;
pub use installed::{
    CapturedExtensions, ExtensionConfiguration, InstalledExtensions, StoredExtension,
};
pub use instances::{CapturedModelInstances, ModelGrant, ModelInstances, StoredModelInstance};
pub use procedures::{ModelProcedure, MODEL_SCHEMA};
pub use reports::ModelReport;
pub use scans::{BoundModelScan, ModelChoice, ModelScanBinding, ModelSignature, ScanRequest};
pub use statistics::{
    CapturedModelStatistics, ModelStatistics, SectionStatistics, StoredModelStatistics,
};
mod manifest;
pub mod models;
mod paths;
mod types;
mod validation;
pub use types::{
    ResolvedTypeExport, TypeExport, TypeExportKey, TypeFormat, TypeFunction, TypeIO, TypeLimits,
};

use super::{
    dependencies::{ObjectAddress, LANGUAGE_CLASS, PROCEDURE_CLASS},
    languages::{
        language_name, PLPGSQL_CALL_HANDLER, PLPGSQL_EXTENSION, PLPGSQL_INLINE_HANDLER,
        PLPGSQL_LANGUAGE, PLPGSQL_VALIDATOR,
    },
    PG_CATALOG_SCHEMA,
};
pub use manifest::{
    ExtensionControl, ExtensionVersion, PackageManifest, RegistryLimits, SQLExtension,
    UpdateScript, PACKAGE_PROTOCOL,
};
use paths::ScriptGraph;
pub use paths::{Script, UpdatePaths};
use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock},
};

#[derive(Debug, thiserror::Error)]
pub enum PackageError {
    #[error("unsupported extension package protocol {0}")]
    Protocol(u16),
    #[error("extension registry exceeds its {0} limit")]
    Limit(&'static str),
    #[error("invalid extension package {0}: {1}")]
    Invalid(&'static str, String),
    #[error("duplicate {0} {1:?}")]
    Duplicate(&'static str, String),
    #[error("missing required {0} {1:?}")]
    Missing(&'static str, String),
    #[error("cyclic {0} dependencies")]
    Cycle(&'static str),
    #[error("extension manifest digest mismatch for {0:?}")]
    Digest(String),
    #[error("invalid extension manifest: {0}")]
    JSON(#[from] serde_json::Error),
}

/// The descriptor identity is independent of a process address or host implementation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageIdentity {
    pub key: String,
    pub revision: String,
    pub digest: [u8; 32],
}

#[derive(Debug)]
pub struct RegisteredExtension {
    package: Arc<PackageIdentity>,
    definition: SQLExtension,
    graph: ScriptGraph,
    bootstrap: Option<BootstrapExtension>,
}

impl RegisteredExtension {
    pub fn package(&self) -> &PackageIdentity {
        &self.package
    }

    pub fn definition(&self) -> &SQLExtension {
        &self.definition
    }

    pub fn bootstrap(&self) -> Option<&BootstrapExtension> {
        self.bootstrap.as_ref()
    }

    /// An indirect install uses the initial schema and comment, with the
    /// target version's privilege, relocation and dependency policies.
    pub fn available_versions(&self) -> impl Iterator<Item = AvailableVersion<'_>> {
        let extension = &self.definition;
        extension
            .versions
            .iter()
            .enumerate()
            .filter_map(|(index, version)| {
                let root = self.graph.installation_root(index)?;
                Some(AvailableVersion {
                    version: &version.version,
                    initial: extension.effective_control(root),
                    control: extension.effective_control(index),
                })
            })
    }

    /// None as the source selects an installation. An equal update target
    /// selects zero scripts. Unreachable or undeclared targets have no path.
    pub fn scripts(&self, from: Option<&str>, target: &str) -> Option<Vec<Script<'_>>> {
        self.graph.scripts(&self.definition, from, target)
    }
}

pub struct AvailableVersion<'a> {
    pub version: &'a str,
    pub initial: &'a ExtensionControl,
    pub control: &'a ExtensionControl,
}

/// Only host-supplied deployments live in this map. Bootstrap definitions
/// belong to the built-in SQL catalog and cannot be replaced by registration.
#[derive(Clone, Debug, Default)]
pub struct ExtensionRegistry {
    registered: Arc<BTreeMap<String, RegisteredExtension>>,
    export_index: Arc<BTreeMap<String, types::ExportIndex>>,
}

impl ExtensionRegistry {
    pub fn bootstrap_descriptions() -> impl Iterator<Item = (ObjectAddress, &'static str)> {
        std::iter::once(&*PLPGSQL).filter_map(|entry| {
            let installation = entry.bootstrap()?;
            Some((
                ObjectAddress::whole(super::dependencies::EXTENSION_CLASS, installation.oid),
                entry.definition.control.comment.as_deref()?,
            ))
        })
    }

    pub fn available(&self) -> impl Iterator<Item = &RegisteredExtension> {
        std::iter::once(&*PLPGSQL).chain(self.registered.values())
    }

    pub fn bootstrap(&self) -> impl Iterator<Item = (&BootstrapExtension, &SQLExtension)> {
        std::iter::once(&*PLPGSQL)
            .filter_map(|extension| Some((extension.bootstrap()?, extension.definition())))
    }

    pub fn get(&self, name: &str) -> Option<&RegisteredExtension> {
        self.registered
            .get(name)
            .or_else(|| (PLPGSQL.definition.name == name).then_some(&*PLPGSQL))
    }
}

#[derive(Debug)]
pub struct BootstrapExtension {
    pub oid: u32,
    pub members: &'static [ObjectAddress],
}

const BUNDLED_KEY: &str = "io.cognica.uqa.plpgsql";
const PLPGSQL_MEMBERS: &[ObjectAddress] = &[
    ObjectAddress::whole(PROCEDURE_CLASS, PLPGSQL_CALL_HANDLER),
    ObjectAddress::whole(PROCEDURE_CLASS, PLPGSQL_INLINE_HANDLER),
    ObjectAddress::whole(PROCEDURE_CLASS, PLPGSQL_VALIDATOR),
    ObjectAddress::whole(LANGUAGE_CLASS, PLPGSQL_LANGUAGE),
];
static PLPGSQL: LazyLock<RegisteredExtension> = LazyLock::new(|| {
    let mut extension = SQLExtension::new(
        language_name(PLPGSQL_LANGUAGE).expect("bundled language identity"),
        "1.0",
        "",
    );
    extension.control.comment = Some("PL/pgSQL procedural language".into());
    extension.control.trusted = true;
    extension.control.schema = Some(PG_CATALOG_SCHEMA.into());
    let mut manifest = PackageManifest::new(
        BUNDLED_KEY,
        extension.default_version.clone(),
        vec![extension],
    );
    let digest = manifest
        .digest(&mut RegistryLimits::default().bytes)
        .expect("fixed descriptor fits");
    let definition = manifest.extensions.pop().expect("one bundled language");
    RegisteredExtension {
        package: Arc::new(PackageIdentity {
            key: manifest.key,
            revision: manifest.revision,
            digest,
        }),
        graph: ScriptGraph::build(&definition).expect("bundled extension has a direct install"),
        definition,
        bootstrap: Some(BootstrapExtension {
            oid: PLPGSQL_EXTENSION,
            members: PLPGSQL_MEMBERS,
        }),
    }
});

#[derive(Default)]
pub struct ExtensionRegistryBuilder {
    remaining: RegistryLimits,
    packages: BTreeMap<String, Vec<String>>,
    registered: BTreeMap<String, RegisteredExtension>,
}

impl ExtensionRegistryBuilder {
    pub fn remaining_limits(&self) -> RegistryLimits {
        self.remaining
    }

    pub fn with_limits(limits: RegistryLimits) -> Self {
        Self {
            remaining: limits,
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

    /// Return the admitted identity so a native host can bind its executable
    /// to the same normalized manifest without parsing or hashing it again.
    pub fn register_json_package(
        self,
        input: &[u8],
        expected: Option<[u8; 32]>,
    ) -> Result<(Self, Arc<PackageIdentity>), PackageError> {
        if input.len() > self.remaining.bytes {
            return Err(PackageError::Limit("manifest bytes"));
        }
        self.register_package(serde_json::from_slice(input)?, expected)
    }

    pub fn register(self, package: PackageManifest) -> Result<Self, PackageError> {
        self.register_verified(package, None)
    }

    pub fn register_verified(
        self,
        package: PackageManifest,
        expected: Option<[u8; 32]>,
    ) -> Result<Self, PackageError> {
        self.register_package(package, expected)
            .map(|(registry, _)| registry)
    }

    /// Bind executable exports to the exact identity admitted by this builder.
    pub fn register_package(
        mut self,
        mut package: PackageManifest,
        expected: Option<[u8; 32]>,
    ) -> Result<(Self, Arc<PackageIdentity>), PackageError> {
        let digest = package.prepare(&mut self.remaining)?;
        if expected.is_some_and(|expected| digest != expected) {
            return Err(PackageError::Digest(package.key));
        }
        if self
            .packages
            .insert(package.key.clone(), package.dependencies)
            .is_some()
        {
            return Err(PackageError::Duplicate("package", package.key));
        }
        let identity = Arc::new(PackageIdentity {
            key: package.key,
            revision: package.revision,
            digest,
        });
        for definition in package.extensions {
            if self.registered.contains_key(&definition.name)
                || PLPGSQL.definition.name == definition.name
            {
                return Err(PackageError::Duplicate("SQL extension", definition.name));
            }
            let graph = ScriptGraph::build(&definition)?;
            self.registered.insert(
                definition.name.clone(),
                RegisteredExtension {
                    package: Arc::clone(&identity),
                    definition,
                    graph,
                    bootstrap: None,
                },
            );
        }
        Ok((self, identity))
    }

    /// Resolve forward references only after all packages are present.
    pub fn seal(self) -> Result<ExtensionRegistry, PackageError> {
        validation::dependencies(&self.packages, &self.registered)?;
        Ok(ExtensionRegistry {
            export_index: Arc::new(types::ExportIndex::build(self.registered.values())),
            registered: Arc::new(self.registered),
        })
    }
}

#[cfg(test)]
mod tests;
