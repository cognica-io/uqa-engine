//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Canonical SQL package descriptors. Deployment objects are never serialized with a package.

use super::PackageError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, Write};

/// Schema and digest domain of the registered SQL package contract.
pub const PACKAGE_PROTOCOL: u16 = 1;

/// Limits apply to the complete registry, including SQL text. The host can lower
/// the admission budget without changing a manifest or its digest.
#[derive(Clone, Copy, Debug)]
pub struct RegistryLimits {
    pub bytes: usize,
    pub scripts: usize,
}

impl Default for RegistryLimits {
    fn default() -> Self {
        Self {
            bytes: 16 * 1024 * 1024,
            scripts: 4096,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageManifest {
    pub protocol: u16,
    pub key: String,
    pub revision: String,
    #[serde(default)]
    pub dependencies: Vec<String>,
    pub extensions: Vec<SQLExtension>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SQLExtension {
    pub name: String,
    pub default_version: String,
    #[serde(default)]
    pub control: ExtensionControl,
    pub versions: Vec<ExtensionVersion>,
    #[serde(default)]
    pub updates: Vec<UpdateScript>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<super::TypeExport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<super::models::ModelExport>,
}

/// Effective control metadata. The order of required extensions determines
/// their schemas' order in the script search path.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExtensionControl {
    pub comment: Option<String>,
    /// Literal replacement for the module placeholder in this version's scripts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub module_pathname: Option<String>,
    pub schema: Option<String>,
    pub superuser: bool,
    pub trusted: bool,
    pub relocatable: bool,
    pub requires: Vec<String>,
    pub no_relocate: Vec<String>,
}

impl Default for ExtensionControl {
    fn default() -> Self {
        Self {
            comment: None,
            module_pathname: None,
            schema: None,
            superuser: true,
            trusted: false,
            relocatable: false,
            requires: Vec::new(),
            no_relocate: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionVersion {
    pub version: String,
    /// None denotes an update-only version. An empty script is a valid installation.
    pub install: Option<String>,
    /// If present, the complete effective control for this version.
    pub control: Option<ExtensionControl>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateScript {
    pub from: String,
    pub to: String,
    pub sql: String,
}

impl PackageManifest {
    pub fn new(
        key: impl Into<String>,
        revision: impl Into<String>,
        extensions: Vec<SQLExtension>,
    ) -> Self {
        Self {
            protocol: PACKAGE_PROTOCOL,
            key: key.into(),
            revision: revision.into(),
            dependencies: Vec::new(),
            extensions,
        }
    }

    /// Compute the same logical digest used for registration without trusting
    /// the order of a manifest supplied by a host.
    pub fn canonical_digest(
        mut self,
        mut limits: RegistryLimits,
    ) -> Result<[u8; 32], PackageError> {
        self.prepare(&mut limits)
    }

    pub(super) fn prepare(
        &mut self,
        limits: &mut RegistryLimits,
    ) -> Result<[u8; 32], PackageError> {
        self.validate(limits)?;
        self.normalize();
        self.digest(&mut limits.bytes)
    }

    fn normalize(&mut self) {
        self.dependencies.sort_unstable();
        self.extensions.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        for extension in &mut self.extensions {
            extension
                .versions
                .sort_unstable_by(|a, b| a.version.cmp(&b.version));
            extension
                .updates
                .sort_unstable_by(|a, b| (&a.from, &a.to).cmp(&(&b.from, &b.to)));
            extension.models.sort_unstable_by_key(|model| model.id);
            for model in &mut extension.models {
                model.normalize();
            }
            extension.types.sort_unstable_by_key(|ty| ty.id);
            for ty in &mut extension.types {
                ty.formats.sort_unstable_by_key(|format| format.number);
            }
            extension.control.no_relocate.sort_unstable();
            for version in &mut extension.versions {
                if let Some(control) = &mut version.control {
                    control.no_relocate.sort_unstable();
                }
            }
        }
    }

    /// Canonical JSON has declaration field order, sorted sets and no insignificant
    /// whitespace. Only strings, arrays, booleans, null and unsigned integers occur.
    pub(super) fn digest(&self, remaining: &mut usize) -> Result<[u8; 32], PackageError> {
        let mut writer = DescriptorWriter {
            remaining: *remaining,
            digest: Sha256::new(),
        };
        serde_json::to_writer(&mut writer, self)
            .map_err(|_| PackageError::Limit("manifest bytes"))?;
        *remaining = writer.remaining;
        Ok(writer.digest.finalize().into())
    }
}

struct DescriptorWriter {
    remaining: usize,
    digest: Sha256,
}

impl Write for DescriptorWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.remaining = self
            .remaining
            .checked_sub(bytes.len())
            .ok_or(io::ErrorKind::FileTooLarge)?;
        self.digest.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl SQLExtension {
    pub fn new(
        name: impl Into<String>,
        version: impl Into<String>,
        script: impl Into<String>,
    ) -> Self {
        let version = version.into();
        Self {
            name: name.into(),
            default_version: version.clone(),
            control: ExtensionControl::default(),
            versions: vec![ExtensionVersion {
                version,
                install: Some(script.into()),
                control: None,
            }],
            updates: Vec::new(),
            types: Vec::new(),
            models: Vec::new(),
        }
    }
}
