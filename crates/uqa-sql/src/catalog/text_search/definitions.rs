//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Configuration identities and the ordered dictionary chains of their parser tokens.

mod stored;

use super::{
    default_token_types, InstalledConfiguration, InstalledDictionary, CONFIGURATIONS,
    DEFAULT_PARSER_OID,
};
use crate::ast::TextSearchObjectKind;
use crate::catalog::dependencies::ObjectAddress;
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
    memory::{Produced, ProductionControl, ProductionVec},
    RelationIdentity,
};

pub type TextSearchDefinitions = DefinitionRegistry<ObjectAddress, TextSearchChange>;
pub type CapturedTextSearchDefinitions = CapturedDefinitions<ObjectAddress, TextSearchChange>;

/// Removing an installed object records its absence in subsequent catalog snapshots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextSearchChange {
    Configuration(Configuration),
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
pub struct TextSearchObjectRef<'a> {
    pub schema: &'a str,
    pub name: &'a str,
    pub owner: RoleIdentity,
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
    pub fn object(self) -> TextSearchObjectRef<'a> {
        TextSearchObjectRef {
            schema: self.schema,
            name: self.name,
            owner: self.owner,
        }
    }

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

    pub fn copy_mappings(
        self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<(i32, u32)>>, SQLError> {
        let mut mappings = ProductionVec::new(*control);
        for (token, _, dictionary) in self.mappings() {
            control.check()?;
            mappings.push_copy((token, dictionary))?;
        }
        Ok(mappings.finish()?)
    }
}

impl TextSearchDefinitions {
    /// Installed rows and committed or session-private replacements share one SQL identity.
    pub fn configurations(&self) -> impl Iterator<Item = ConfigurationRef<'_>> {
        let installed = CONFIGURATIONS
            .iter()
            .filter(|cfg| !self.contains_key(&TextSearchObjectKind::Configuration.address(cfg.oid)))
            .map(ConfigurationRef::installed);
        let stored = self.iter().filter_map(|(key, change)| match change {
            TextSearchChange::Configuration(cfg) => {
                Some(ConfigurationRef::stored(key.object_id, cfg))
            }
            TextSearchChange::Removed => None,
        });
        installed.chain(stored)
    }

    pub fn dictionaries(&self) -> impl Iterator<Item = &'static InstalledDictionary> + '_ {
        CONFIGURATIONS
            .iter()
            .map(|cfg| &cfg.dictionary)
            .filter(|dict| !self.contains_key(&TextSearchObjectKind::Dictionary.address(dict.oid)))
    }

    /// Resolve within one schema for both the search path and type output.
    pub fn named_oid(
        &self,
        kind: TextSearchObjectKind,
        schema: &str,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<u32>, SQLError> {
        match kind {
            TextSearchObjectKind::Configuration => {
                for config in self.configurations() {
                    control.check()?;
                    if config.schema == schema && config.name == name {
                        return Ok(Some(config.oid));
                    }
                }
            }
            TextSearchObjectKind::Dictionary => {
                if schema == crate::catalog::PG_CATALOG_SCHEMA {
                    for dict in self.dictionaries() {
                        control.check()?;
                        if dict.name == name {
                            return Ok(Some(dict.oid));
                        }
                    }
                }
            }
        }
        Ok(None)
    }

    pub fn dictionary(&self, oid: u32) -> Option<&'static InstalledDictionary> {
        self.dictionaries().find(|dict| dict.oid == oid)
    }

    pub fn object(&self, address: ObjectAddress) -> Option<TextSearchObjectRef<'_>> {
        match TextSearchObjectKind::from_address(address)? {
            TextSearchObjectKind::Configuration => self
                .configuration(address.object_id)
                .map(ConfigurationRef::object),
            TextSearchObjectKind::Dictionary => {
                self.dictionary(address.object_id)
                    .map(|dict| TextSearchObjectRef {
                        schema: "pg_catalog",
                        name: dict.name,
                        owner: RoleIdentity::BOOTSTRAP,
                    })
            }
        }
    }

    pub fn configuration(&self, oid: u32) -> Option<ConfigurationRef<'_>> {
        match self.get(&TextSearchObjectKind::Configuration.address(oid)) {
            Some(TextSearchChange::Configuration(config)) => {
                Some(ConfigurationRef::stored(oid, config))
            }
            Some(TextSearchChange::Removed) => None,
            None => CONFIGURATIONS
                .iter()
                .find(|cfg| cfg.oid == oid)
                .map(ConfigurationRef::installed),
        }
    }
}

impl sealed::Definition for TextSearchChange {}
impl StoredDefinition<ObjectAddress> for TextSearchChange {
    fn is_temporary(&self, _: &ObjectAddress) -> bool {
        matches!(self, Self::Configuration(config) if crate::catalog::temporary_namespace::is_temporary_schema_name(&config.identity.schema))
    }

    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        let output = SyntaxProduction::new(*control);
        let change = match self {
            Self::Configuration(config) => Self::Configuration(Configuration {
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

impl TextSearchChange {
    pub(crate) fn validate_header(&self, key: ObjectAddress) -> Result<(), SQLError> {
        let kind = TextSearchObjectKind::from_address(key)
            .ok_or_else(|| invalid_definition("text search object address"))?;
        let oid = key.object_id;
        let installed = kind.is_installed(oid);
        if oid < crate::catalog::oids::FIRST_NORMAL_OBJECT_ID && !installed {
            return Err(invalid_definition("text search object OID"));
        }
        match self {
            Self::Removed if !installed || oid == kind.pinned_oid() => {
                Err(invalid_definition("removed text search object"))
            }
            Self::Configuration(config)
                if kind != TextSearchObjectKind::Configuration
                    || !config.owner.is_valid()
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
