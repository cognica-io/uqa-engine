//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database-owned extension identities and dependencies. SQL text, callback
//! pointers and the host's other available packages never enter a catalog record.

use super::{ExtensionRegistry, PackageError, RegisteredExtension};
use crate::{
    catalog::{
        dependencies::ObjectAddress,
        named_definitions::{CapturedNamedDefinitions, NamedDefinitions},
        roles::RoleIdentity,
    },
    SQLError,
};
use serde::{Deserialize, Serialize};
use std::{fmt::Write, num::NonZeroU32};

pub type InstalledExtensions = NamedDefinitions<StoredExtension>;
pub type CapturedExtensions = CapturedNamedDefinitions<StoredExtension>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionConfiguration {
    pub relation: NonZeroU32,
    pub condition: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredExtension {
    pub oid: NonZeroU32,
    pub owner: RoleIdentity,
    pub namespace: NonZeroU32,
    pub relocatable: bool,
    pub version: String,
    pub package: String,
    pub contract: String,
    pub prerequisites: Vec<NonZeroU32>,
    pub members: Vec<ObjectAddress>,
    pub configuration: Vec<ExtensionConfiguration>,
}

impl super::PackageIdentity {
    pub fn contract(&self) -> String {
        let mut result = String::with_capacity(self.digest.len() * 2);
        for byte in self.digest {
            write!(&mut result, "{byte:02x}").expect("format a digest into a string");
        }
        result
    }
}

impl StoredExtension {
    /// `PostgreSQL` clears the dump entry only on an explicit membership removal.
    /// A script can drop a configured table and leave a historical OID in extconfig.
    pub fn detach(&mut self, removed: &std::collections::BTreeSet<ObjectAddress>) {
        self.members.retain(|address| !removed.contains(address));
        self.configuration.retain(|entry| {
            !removed.contains(&ObjectAddress::whole(
                crate::catalog::dependencies::RELATION_CLASS,
                entry.relation.get(),
            ))
        });
    }

    pub(crate) fn validate_record(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        control.check()?;
        if !self.valid_definition() {
            return Err(crate::ast::stored_input::invalid().into());
        }
        Ok(())
    }

    pub fn valid_definition(&self) -> bool {
        self.owner.is_valid()
            && super::validation::script_component(&self.version)
            && !self.package.is_empty()
            && !self.package.contains('\0')
            && self.contract.len() == <sha2::Sha256 as sha2::Digest>::output_size() * 2
            && self
                .contract
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && self.members.windows(2).all(|pair| pair[0] < pair[1])
            && self
                .members
                .iter()
                .all(|m| m.class_id != 0 && m.object_id != 0 && m.sub_id == 0)
            && !self.prerequisites.contains(&self.oid)
            && self
                .configuration
                .iter()
                .all(|entry| !entry.condition.contains('\0'))
    }
}

impl ExtensionRegistry {
    /// Require exact descriptor identity for a database-owned package. A version
    /// label alone cannot authorize a different script or implementation.
    pub fn resolve_installation(
        &self,
        name: &str,
        row: &StoredExtension,
    ) -> Result<&RegisteredExtension, PackageError> {
        let selected = self
            .get(name)
            .ok_or_else(|| PackageError::Missing("installed extension", name.into()))?;
        if selected.bootstrap().is_some()
            || row.package != selected.package().key
            || row.contract != selected.package().contract()
        {
            return Err(PackageError::Digest(row.package.clone()));
        }
        let version = selected.definition().index(&row.version)?;
        if selected.graph.installation_root(version).is_none()
            || selected.definition().effective_control(version).relocatable != row.relocatable
        {
            return Err(PackageError::Invalid(
                "installed extension version",
                row.version.clone(),
            ));
        }
        Ok(selected)
    }
}
