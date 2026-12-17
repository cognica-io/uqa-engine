//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Serializable base-type declarations and package symbol resolution.
//! Function pointers and host objects stay outside the SQL catalog.

use super::{ExtensionRegistry, PackageError, RegisteredExtension};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU32,
    sync::Arc,
};
use uqa_core::extensions::{ExtensionTypeIdentity, StorageIdentity, StorageLayout};

mod signature;

/// A stable package-local identity survives SQL renames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TypeExportKey(pub NonZeroU32);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypeExport {
    pub id: TypeExportKey,
    pub semantic_revision: String,
    pub domain: String,
    pub formats: Vec<TypeFormat>,
    pub writable: NonZeroU32,
    pub io: TypeIO,
    pub limits: TypeLimits,
}

/// Per-invocation bounds, including transient callback allocations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypeLimits {
    pub memory_bytes: NonZeroU32,
    pub text_bytes: u32,
    pub binary_bytes: Option<u32>,
}

/// The length of the physical domain payload, excluding envelope metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypeFormat {
    pub number: NonZeroU32,
    pub maximum_bytes: u32,
}

/// The symbol selected by a declaration in the package's SQL script.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypeIO {
    pub input: String,
    pub output: String,
    pub receive: Option<String>,
    pub send: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum TypeFunction {
    Input,
    Output,
    Receive,
    Send,
}

impl TypeIO {
    pub fn symbols(&self) -> impl Iterator<Item = (&str, TypeFunction)> {
        [
            (Some(self.input.as_str()), TypeFunction::Input),
            (Some(self.output.as_str()), TypeFunction::Output),
            (self.receive.as_deref(), TypeFunction::Receive),
            (self.send.as_deref(), TypeFunction::Send),
        ]
        .into_iter()
        .filter_map(|(symbol, operation)| Some((symbol?, operation)))
    }
}

impl TypeExport {
    pub(super) fn validate<'a>(
        &'a self,
        symbols: &mut BTreeSet<&'a str>,
    ) -> Result<(), PackageError> {
        for (kind, text) in [
            ("type revision", &self.semantic_revision),
            ("type domain", &self.domain),
        ] {
            if text.is_empty() || text.contains('\0') {
                return Err(PackageError::Invalid(kind, text.clone()));
            }
        }
        if self.limits.binary_bytes.is_some()
            != (self.io.receive.is_some() || self.io.send.is_some())
        {
            return Err(PackageError::Invalid(
                "type binary limit",
                self.id.0.to_string(),
            ));
        }
        let mut formats = BTreeSet::new();
        for format in &self.formats {
            if !formats.insert(format.number) {
                return Err(PackageError::Duplicate(
                    "type storage format",
                    format.number.to_string(),
                ));
            }
        }
        if !formats.contains(&self.writable) {
            return Err(PackageError::Missing(
                "writable type format",
                self.writable.to_string(),
            ));
        }
        for (symbol, _) in self.io.symbols() {
            if symbol.is_empty() || symbol.contains('\0') {
                return Err(PackageError::Invalid("type symbol", symbol.into()));
            }
            if !symbols.insert(symbol) {
                return Err(PackageError::Duplicate("package symbol", symbol.into()));
            }
        }
        Ok(())
    }

    /// The registration boundary sorts formats once, independently of input order.
    pub fn layout(&self, ty: ExtensionTypeIdentity, format: NonZeroU32) -> Option<StorageLayout> {
        let declared = self.formats.iter().find(|f| f.number == format)?;
        Some(StorageLayout {
            identity: StorageIdentity { ty, format },
            maximum_bytes: usize::try_from(declared.maximum_bytes).ok()?,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ResolvedTypeExport<'a> {
    pub extension: &'a RegisteredExtension,
    pub descriptor: &'a TypeExport,
}

/// Offsets refer to the final, sorted declaration order in this same
/// immutable snapshot. No pointer into a movable descriptor is retained.
#[derive(Debug, Default)]
pub(super) struct ExportIndex {
    pub(super) models: BTreeMap<super::models::ModelExportKey, (Arc<str>, usize)>,
    definitions: BTreeMap<TypeExportKey, (Arc<str>, usize)>,
    symbols: BTreeMap<String, (TypeExportKey, TypeFunction)>,
}

impl ExportIndex {
    pub(super) fn build<'a>(
        entries: impl Iterator<Item = &'a RegisteredExtension>,
    ) -> BTreeMap<String, Self> {
        let mut packages = BTreeMap::<String, Self>::new();
        for entry in entries.filter(|entry| {
            !entry.definition().types.is_empty() || !entry.definition().models.is_empty()
        }) {
            let index = packages.entry(entry.package().key.clone()).or_default();
            let name = Arc::<str>::from(entry.definition().name.as_str());
            for (offset, descriptor) in entry.definition().models.iter().enumerate() {
                index
                    .models
                    .insert(descriptor.id, (Arc::clone(&name), offset));
            }
            for (offset, descriptor) in entry.definition().types.iter().enumerate() {
                index
                    .definitions
                    .insert(descriptor.id, (Arc::clone(&name), offset));
                for (symbol, operation) in descriptor.io.symbols() {
                    index
                        .symbols
                        .insert(symbol.into(), (descriptor.id, operation));
                }
            }
        }
        packages
    }
}

impl ExtensionRegistry {
    pub fn type_exports(&self) -> impl Iterator<Item = ResolvedTypeExport<'_>> {
        self.available().flat_map(|extension| {
            extension
                .definition()
                .types
                .iter()
                .map(move |descriptor| ResolvedTypeExport {
                    extension,
                    descriptor,
                })
        })
    }

    pub fn type_export(&self, package: &str, id: TypeExportKey) -> Option<ResolvedTypeExport<'_>> {
        let (name, offset) = self.export_index.get(package)?.definitions.get(&id)?;
        let extension = self.get(name)?;
        Some(ResolvedTypeExport {
            extension,
            descriptor: extension.definition().types.get(*offset)?,
        })
    }

    /// Resolve a module and an external symbol exactly once, at function binding.
    pub fn type_symbol(
        &self,
        package: &str,
        symbol: &str,
    ) -> Option<(ResolvedTypeExport<'_>, TypeFunction)> {
        let &(id, operation) = self.export_index.get(package)?.symbols.get(symbol)?;
        Some((self.type_export(package, id)?, operation))
    }
}

#[cfg(test)]
mod tests;
