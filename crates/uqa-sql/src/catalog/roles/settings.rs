//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database and role defaults stored in `pg_db_role_setting`.

mod stored;

use super::RoleIdentity;
use crate::{
    catalog::named_definitions::{
        sealed, CapturedDefinitions, DefinitionKey, DefinitionRegistry, StoredDefinition,
    },
    plan::copy::SyntaxProduction,
    SQLError,
};
use serde::{Deserialize, Serialize};
use uqa_core::memory::{Produced, ProductionControl};

pub type RoleSettings = DefinitionRegistry<RoleSettingKey, RoleSettingValues>;
pub type CapturedRoleSettings = CapturedDefinitions<RoleSettingKey, RoleSettingValues>;

/// A zero database OID applies to every database. An absent role applies to every login.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RoleSettingKey {
    pub database: u32,
    pub role: Option<RoleIdentity>,
}

/// Entries retain insertion order. The setting value may contain an equals sign.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RoleSettingValues(pub Vec<(String, String)>);

impl RoleSettingKey {
    pub(crate) fn validate_database(self) -> Result<(), SQLError> {
        if self.database == 0 || i64::from(self.database) == crate::catalog::DATABASE_OID {
            Ok(())
        } else {
            Err(SQLError::Internal(
                "role setting references an unknown database".into(),
            ))
        }
    }
}

impl sealed::Key for RoleSettingKey {}
impl DefinitionKey for RoleSettingKey {
    type View = Self;
    fn payload_bytes(&self) -> usize {
        0
    }
}

impl sealed::Definition for RoleSettingValues {}
impl StoredDefinition<RoleSettingKey> for RoleSettingValues {
    fn is_temporary(&self, _: &RoleSettingKey) -> bool {
        false
    }

    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        let output = SyntaxProduction::new(*control);
        let mut entries = output.vector(self.0.len())?;
        for (name, value) in &self.0 {
            entries.push((output.text(name)?, output.text(value)?))?;
        }
        let entries = entries.finish()?;
        output.finish(Self(entries))
    }
}
