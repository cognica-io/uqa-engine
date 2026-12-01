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

/// Setting names retain their original spelling but have ASCII case-insensitive identity.
pub(crate) struct RoleSettingNames<'a>(uqa_core::memory::BudgetedMap<SettingName<'a>, ()>);

struct SettingName<'a>(&'a str);

impl PartialEq for SettingName<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(other.0)
    }
}
impl Eq for SettingName<'_> {}
impl PartialOrd for SettingName<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for SettingName<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0
            .bytes()
            .map(|byte| byte.to_ascii_lowercase())
            .cmp(other.0.bytes().map(|byte| byte.to_ascii_lowercase()))
    }
}

impl<'a> RoleSettingNames<'a> {
    pub(crate) fn new(memory: &uqa_core::memory::MemoryBudget) -> Self {
        Self(uqa_core::memory::BudgetedMap::new(memory))
    }

    pub(crate) fn insert(&mut self, name: &'a str) -> Result<(), SQLError> {
        if name.is_empty()
            || name.contains(['\0', '='])
            || self.0.insert(SettingName(name), ())?.is_some()
        {
            return Err(SQLError::Internal(
                "invalid or duplicate role setting name".into(),
            ));
        }
        Ok(())
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_and_native_readers_reject_case_variants_of_the_same_parameter() {
        let memory = uqa_core::memory::MemoryBudget::new(1 << 20);
        let token = uqa_core::CancellationToken::new();
        let control = ProductionControl::new(&memory, &token, &token);
        let key = RoleSettingKey {
            database: 0,
            role: None,
        };
        let mut source = RoleSettings::with_budget(&memory);
        source
            .insert(
                key,
                RoleSettingValues(vec![
                    ("work_mem".into(), "4MB".into()),
                    ("WORK_MEM".into(), "5MB".into()),
                ]),
            )
            .unwrap();
        let captured = source.capture(&control).unwrap();
        let mut bytes = Vec::new();
        captured.write_image(&mut bytes, &token).unwrap();
        let binary = RoleSettings::read_image(&mut bytes.as_slice(), &memory, &token).unwrap_err();
        let mut restored = RoleSettings::with_budget(&memory);
        let json = restored
            .read_stored(
                r#"{"database":0,"role":null,"settings":[["work_mem","4MB"],["WORK_MEM","5MB"]]}"#,
                &super::super::RoleDefinitions::with_budget(&memory),
                &control,
            )
            .unwrap_err();
        assert_eq!(json.to_string(), binary.to_string());
        assert!(json.to_string().contains("duplicate role setting name"));
        assert!(restored.is_empty());
    }
}
