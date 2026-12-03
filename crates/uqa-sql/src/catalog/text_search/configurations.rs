//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Configuration identities and the ordered dictionary chains of their parser tokens.

mod stored;

use super::{default_token_types, InstalledConfiguration, CONFIGURATIONS, DEFAULT_PARSER_OID};
use crate::{
    catalog::named_definitions::{
        sealed, CapturedDefinitions, DefinitionRegistry, StoredDefinition,
    },
    plan::copy::SyntaxProduction,
    SQLError,
};
use serde::Serialize;
use uqa_core::{
    catalog_role::RoleIdentity,
    memory::{Produced, ProductionControl},
    RelationIdentity,
};

pub type Configurations = DefinitionRegistry<u32, ConfigurationChange>;
pub type CapturedConfigurations = CapturedDefinitions<u32, ConfigurationChange>;

/// A removed installed configuration stays hidden when the system catalog is reopened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigurationChange {
    Defined(Configuration),
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Configuration {
    #[serde(flatten)]
    pub identity: RelationIdentity,
    pub owner: RoleIdentity,
    pub parser: u32,
    /// Ordered by token type, then by dictionary position within that token's chain.
    pub mappings: Vec<(i32, u32)>,
}

#[derive(Clone, Copy)]
enum Mappings<'a> {
    Installed(&'static InstalledConfiguration),
    Stored(&'a [(i32, u32)]),
}

#[derive(Clone, Copy)]
pub struct ConfigurationRef<'a> {
    pub oid: u32,
    pub schema: &'a str,
    pub name: &'a str,
    pub owner: RoleIdentity,
    pub parser: u32,
    mappings: Mappings<'a>,
}

impl<'a> ConfigurationRef<'a> {
    pub fn identity(self) -> RelationIdentity {
        RelationIdentity::new(self.schema, self.name)
    }

    fn installed(config: &'static InstalledConfiguration) -> Self {
        Self {
            oid: config.oid,
            schema: "pg_catalog",
            name: config.name,
            owner: RoleIdentity::BOOTSTRAP,
            parser: DEFAULT_PARSER_OID,
            mappings: Mappings::Installed(config),
        }
    }

    fn stored(oid: u32, config: &'a Configuration) -> Self {
        Self {
            oid,
            schema: &config.identity.schema,
            name: &config.identity.name,
            owner: config.owner,
            parser: config.parser,
            mappings: Mappings::Stored(&config.mappings),
        }
    }

    /// Read dictionary OIDs in the same order used by normalization and `pg_ts_config_map`.
    pub fn dictionaries(self, token: i32) -> impl Iterator<Item = u32> + 'a {
        let (first, chain) = match self.mappings {
            Mappings::Installed(config) => (config.dictionary_for_token(token), &[][..]),
            Mappings::Stored(mappings) => {
                let start = mappings.partition_point(|&(id, _)| id < token);
                let length = mappings[start..].partition_point(|&(id, _)| id == token);
                (None, &mappings[start..start + length])
            }
        };
        first.into_iter().chain(chain.iter().map(|&(_, dict)| dict))
    }

    pub fn mappings(self) -> impl Iterator<Item = (i32, i32, u32)> + 'a {
        default_token_types().flat_map(move |(token, _, _)| {
            (1..)
                .zip(self.dictionaries(token))
                .map(move |(position, dict)| (token, position, dict))
        })
    }
}

impl Configurations {
    /// Installed rows and committed or session-private replacements share one SQL identity.
    pub fn configurations(&self) -> impl Iterator<Item = ConfigurationRef<'_>> {
        let installed = CONFIGURATIONS
            .iter()
            .filter(|cfg| !self.contains_key(&cfg.oid))
            .map(ConfigurationRef::installed);
        let stored = self.iter().filter_map(|(&oid, change)| match change {
            ConfigurationChange::Defined(cfg) => Some(ConfigurationRef::stored(oid, cfg)),
            ConfigurationChange::Removed => None,
        });
        installed.chain(stored)
    }

    pub fn configuration(&self, oid: u32) -> Option<ConfigurationRef<'_>> {
        match self.get(&oid) {
            Some(ConfigurationChange::Defined(config)) => {
                Some(ConfigurationRef::stored(oid, config))
            }
            Some(ConfigurationChange::Removed) => None,
            None => CONFIGURATIONS
                .iter()
                .find(|cfg| cfg.oid == oid)
                .map(ConfigurationRef::installed),
        }
    }
}

impl sealed::Definition for ConfigurationChange {}
impl StoredDefinition<u32> for ConfigurationChange {
    fn is_temporary(&self, _: &u32) -> bool {
        matches!(self, Self::Defined(config) if crate::catalog::temporary_namespace::is_temporary_schema_name(&config.identity.schema))
    }

    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        let output = SyntaxProduction::new(*control);
        let change = match self {
            Self::Defined(config) => Self::Defined(Configuration {
                identity: output.copy(&config.identity)?,
                owner: config.owner,
                parser: config.parser,
                mappings: output.copy(&config.mappings)?,
            }),
            Self::Removed => Self::Removed,
        };
        output.finish(change)
    }
}

impl Configuration {
    pub(crate) fn validate_mapping(
        previous: Option<(i32, u32)>,
        token: i32,
        dictionary: u32,
    ) -> Result<(), SQLError> {
        if !default_token_types().any(|(id, _, _)| id == token)
            || dictionary == 0
            || previous.is_some_and(|(prior, _)| prior > token)
        {
            return Err(invalid_definition("text search dictionary mapping"));
        }
        Ok(())
    }
}

impl ConfigurationChange {
    pub(crate) fn validate_header(&self, oid: u32) -> Result<(), SQLError> {
        let installed = CONFIGURATIONS.iter().any(|cfg| cfg.oid == oid);
        if oid < crate::catalog::oids::FIRST_NORMAL_OBJECT_ID && !installed {
            return Err(invalid_definition("text search configuration OID"));
        }
        match self {
            Self::Removed if !installed || oid == super::SIMPLE_CONFIGURATION_OID => {
                Err(invalid_definition("removed text search configuration"))
            }
            Self::Defined(config)
                if !config.owner.is_valid()
                    || config.parser != DEFAULT_PARSER_OID
                    || !crate::catalog::array_type_names::valid_type_name(
                        &config.identity.schema,
                    )
                    || !crate::catalog::array_type_names::valid_type_name(
                        &config.identity.name,
                    )
                    || crate::catalog::temporary_namespace::is_temporary_schema_name(
                        &config.identity.schema,
                    ) =>
            {
                Err(invalid_definition("durable text search configuration"))
            }
            _ => Ok(()),
        }
    }
}

fn invalid_definition(detail: &'static str) -> SQLError {
    SQLError::Routine {
        sqlstate: "XX001".into(),
        message: format!("invalid catalog definition: {detail}"),
    }
}
