//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database-owned model identifiers and operation grants. The registry key
//! combines the durable namespace OID with the exact local SQL identifier.
//! A namespace rename changes neither the key nor the stored object identity.

use super::models::{ModelExportKey, ModelFormatID, OperationID};
use crate::{
    catalog::{
        name::valid_stored_identifier,
        named_definitions::{CapturedNamedDefinitions, NamedDefinitions},
        roles::RoleIdentity,
    },
    SQLError,
};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

pub type ModelInstances = NamedDefinitions<StoredModelInstance>;
pub type CapturedModelInstances = CapturedNamedDefinitions<StoredModelInstance>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelGrant {
    pub operation: NonZeroU32,
    pub grantee: RoleIdentity,
    pub grantor: RoleIdentity,
}

impl ModelGrant {
    pub fn operation_id(self) -> OperationID {
        OperationID(self.operation)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredModelInstance {
    pub oid: NonZeroU32,
    pub object_id: [u8; 16],
    pub schema_generation: [u8; 16],
    pub index_generation: [u8; 16],
    pub storage_generation: [u8; 16],
    pub owner: RoleIdentity,
    pub extension: NonZeroU32,
    pub export: NonZeroU32,
    pub format: NonZeroU32,
    pub configuration: String,
    pub grants: Vec<ModelGrant>,
}

impl StoredModelInstance {
    pub fn key(namespace: NonZeroU32, local: &str) -> String {
        format!("{namespace}:{local}")
    }

    pub fn split_key(key: &str) -> Option<(NonZeroU32, &str)> {
        let (prefix, local) = key.split_once(':')?;
        if !prefix.starts_with('0')
            && prefix.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && valid_stored_identifier(local)
        {
            Some((prefix.parse().ok()?, local))
        } else {
            None
        }
    }

    pub(crate) fn valid_key(key: &str) -> bool {
        Self::split_key(key).is_some()
    }

    pub fn require_operation(
        &self,
        operation: OperationID,
        authority: &dyn crate::routines::security::RoutineExecutionAuthority,
    ) -> Result<(), SQLError> {
        if authority.current_user_has_role_identity_privileges(self.owner)
            || self
                .grants
                .iter()
                .filter(|grant| grant.operation_id() == operation)
                .any(|grant| authority.current_user_has_role_identity_privileges(grant.grantee))
        {
            return Ok(());
        }
        Err(SQLError::Routine {
            sqlstate: "42501".into(),
            message: "permission denied for data model operation".into(),
        })
    }

    pub fn model_id(&self) -> ModelExportKey {
        ModelExportKey(self.export)
    }

    pub fn format_id(&self) -> ModelFormatID {
        ModelFormatID(self.format)
    }

    pub fn configuration(&self) -> Result<&serde_json::value::RawValue, SQLError> {
        serde_json::from_str(&self.configuration)
            .map_err(|_| crate::ast::stored_input::invalid().into())
    }

    pub fn valid_definition(&self) -> bool {
        self.owner.is_valid()
            && self.object_id != [0; 16]
            && self.schema_generation != [0; 16]
            && self.index_generation != [0; 16]
            && self.storage_generation != [0; 16]
            && self.configuration().is_ok()
            && self.grants.windows(2).all(|pair| pair[0] < pair[1])
            && self
                .grants
                .iter()
                .all(|grant| grant.grantor.is_valid() && grant.grantee.is_valid())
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
}
