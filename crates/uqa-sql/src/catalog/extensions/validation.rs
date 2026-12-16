//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Admission of host-supplied SQL package descriptors.

use super::{
    ExtensionControl, PackageError, PackageManifest, RegisteredExtension, RegistryLimits,
    SQLExtension, BUNDLED_KEY, PACKAGE_PROTOCOL, PLPGSQL,
};
use crate::catalog::name::valid_stored_identifier;
use std::collections::{BTreeMap, BTreeSet};

impl PackageManifest {
    pub(super) fn validate(&self, remaining: &mut RegistryLimits) -> Result<(), PackageError> {
        if self.protocol != PACKAGE_PROTOCOL {
            return Err(PackageError::Protocol(self.protocol));
        }
        if !self.key.contains('.')
            || self.key.split('.').any(|part| {
                part.is_empty()
                    || !part.as_bytes()[0].is_ascii_alphanumeric()
                    || !part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            })
            || self.key == BUNDLED_KEY
        {
            return Err(PackageError::Invalid("package key", self.key.clone()));
        }
        if self.revision.is_empty() || self.revision.contains('\0') || self.extensions.is_empty() {
            return Err(PackageError::Invalid(
                "package revision or exports",
                self.key.clone(),
            ));
        }
        distinct("package prerequisite", &self.dependencies)?;
        let mut type_ids = BTreeSet::new();
        let mut symbols = BTreeSet::new();
        for extension in &self.extensions {
            extension.validate(remaining)?;
            for ty in &extension.types {
                if !type_ids.insert(ty.id) {
                    return Err(PackageError::Duplicate("type export", ty.id.0.to_string()));
                }
                ty.validate(&mut symbols)?;
            }
        }
        super::models::ModelExport::validate_exports(&self.extensions)
    }
}

fn distinct<'a>(
    kind: &'static str,
    entries: impl IntoIterator<Item = &'a String>,
) -> Result<(), PackageError> {
    let mut seen = BTreeSet::new();
    for entry in entries {
        if !seen.insert(entry) {
            return Err(PackageError::Duplicate(kind, entry.clone()));
        }
    }
    Ok(())
}

pub(super) fn script_component(label: &str) -> bool {
    !label.is_empty()
        && !label.contains(['\0', '/', '\\'])
        && !label.contains("--")
        && !label.starts_with('-')
        && !label.ends_with('-')
}

impl SQLExtension {
    fn validate(&self, remaining: &mut RegistryLimits) -> Result<(), PackageError> {
        remaining.scripts = remaining
            .scripts
            .checked_sub(self.versions.len())
            .and_then(|n| n.checked_sub(self.updates.len()))
            .ok_or(PackageError::Limit("version and update count"))?;
        if !valid_stored_identifier(&self.name) || !script_component(&self.name) {
            return Err(PackageError::Invalid(
                "SQL extension name",
                self.name.clone(),
            ));
        }
        self.control.validate()?;
        distinct("SQL version", self.versions.iter().map(|v| &v.version))?;
        for version in &self.versions {
            if !script_component(&version.version)
                || version
                    .install
                    .as_ref()
                    .is_some_and(|sql| sql.contains('\0'))
            {
                return Err(PackageError::Invalid(
                    "installation script or version",
                    version.version.clone(),
                ));
            }
            if let Some(control) = &version.control {
                control.validate()?;
            }
        }
        if self.updates.iter().any(|script| script.sql.contains('\0')) {
            return Err(PackageError::Invalid("update script", self.name.clone()));
        }
        Ok(())
    }
}

impl ExtensionControl {
    fn validate(&self) -> Result<(), PackageError> {
        if let Some(schema) = &self.schema {
            if self.relocatable || !valid_stored_identifier(schema) {
                return Err(PackageError::Invalid(
                    "fixed extension schema",
                    schema.clone(),
                ));
            }
        }
        for (kind, value) in [
            ("control comment", &self.comment),
            ("control module pathname", &self.module_pathname),
        ] {
            if value.as_deref().is_some_and(|text| text.contains('\0')) {
                return Err(PackageError::Invalid(kind, "NUL character".into()));
            }
        }
        distinct("required extension", &self.requires)?;
        distinct("non-relocatable prerequisite", &self.no_relocate)?;
        for name in &self.no_relocate {
            if !self.requires.contains(name) {
                return Err(PackageError::Invalid(
                    "no_relocate prerequisite",
                    name.clone(),
                ));
            }
        }
        Ok(())
    }
}

pub(super) fn dependencies(
    packages: &BTreeMap<String, Vec<String>>,
    extensions: &BTreeMap<String, RegisteredExtension>,
) -> Result<(), PackageError> {
    let mut package_graph = BTreeMap::from([(BUNDLED_KEY, BTreeSet::new())]);
    for (key, requires) in packages {
        package_graph.insert(key.as_str(), requires.iter().map(String::as_str).collect());
    }
    let mut sql_graph = BTreeMap::from([(PLPGSQL.definition.name.as_str(), BTreeSet::new())]);
    for (name, registered) in extensions {
        let extension = registered.definition();
        let requirements = std::iter::once(&extension.control)
            .chain(
                extension
                    .versions
                    .iter()
                    .filter_map(|version| version.control.as_ref()),
            )
            .flat_map(|control| control.requires.iter().map(String::as_str))
            .collect::<BTreeSet<_>>();
        for dependency in &requirements {
            if let Some(required) = extensions.get(*dependency) {
                if required.package.key != registered.package.key {
                    package_graph
                        .get_mut(registered.package.key.as_str())
                        .expect("registered package")
                        .insert(required.package.key.as_str());
                }
            }
        }
        sql_graph.insert(name.as_str(), requirements);
    }
    acyclic("SQL extension", sql_graph)?;
    acyclic("package", package_graph)
}

/// Remove leaves iteratively so the host's stack depth is independent of the dependency chain.
fn acyclic(
    kind: &'static str,
    mut graph: BTreeMap<&str, BTreeSet<&str>>,
) -> Result<(), PackageError> {
    let mut dependents = BTreeMap::<_, Vec<_>>::new();
    let mut ready = Vec::new();
    for (&name, prerequisites) in &graph {
        if prerequisites.is_empty() {
            ready.push(name);
        }
        for &entry in prerequisites {
            if !graph.contains_key(entry) {
                return Err(PackageError::Missing(kind, entry.into()));
            }
            dependents.entry(entry).or_default().push(name);
        }
    }
    while let Some(node) = ready.pop() {
        graph.remove(node);
        for &dependent in dependents.get(node).into_iter().flatten() {
            let edges = graph.get_mut(dependent).expect("unprocessed dependent");
            edges.remove(node);
            if edges.is_empty() {
                ready.push(dependent);
            }
        }
    }
    if graph.is_empty() {
        Ok(())
    } else {
        Err(PackageError::Cycle(kind))
    }
}
