//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog snapshots retain collation declarations by OID so references survive rename and schema transfer.

use super::{
    system_collation, system_collation_named, system_collations, CollationDefinition,
    SystemCollation,
};
use crate::{
    catalog::named_definitions::{
        sealed, CapturedDefinitions, DefinitionRegistry, StoredDefinition,
    },
    plan::copy::capture_definition_with_control,
    SQLError,
};
use serde::Serialize;
use uqa_core::{
    catalog_role::RoleIdentity,
    memory::{Produced, ProductionControl},
    RelationIdentity,
};

mod stored;

pub type CollationDefinitions = DefinitionRegistry<u32, CollationChange>;
pub type CapturedCollationDefinitions = CapturedDefinitions<u32, CollationChange>;

/// An installed declaration can be renamed, transferred to a new owner or schema, or removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CollationChange {
    Defined(StoredCollation),
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StoredCollation {
    #[serde(flatten)]
    pub identity: RelationIdentity,
    pub owner: RoleIdentity,
    #[serde(flatten)]
    pub definition: CollationDefinition<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CollationRef<'a> {
    pub oid: u32,
    pub schema: &'a str,
    pub name: &'a str,
    pub owner: RoleIdentity,
    pub definition: CollationDefinition<&'a str>,
}

impl From<SystemCollation> for CollationRef<'_> {
    fn from(installed: SystemCollation) -> Self {
        Self {
            oid: installed.oid,
            schema: "pg_catalog",
            name: installed.name,
            owner: RoleIdentity::BOOTSTRAP,
            definition: installed.definition,
        }
    }
}

impl CollationChange {
    pub(crate) fn validate_durable_header(&self, oid: u32) -> Result<(), SQLError> {
        use super::CollationLocale;
        let installed = system_collation(i64::from(oid));
        if oid < crate::catalog::oids::FIRST_NORMAL_OBJECT_ID && installed.is_none() {
            return Err(invalid_definition("collation OID"));
        }
        let Self::Defined(stored) = self else {
            return if super::system::installed_icu(oid).is_some() {
                Ok(())
            } else {
                Err(invalid_definition("removed collation OID"))
            };
        };
        if !stored.owner.is_valid()
            || !crate::catalog::array_type_names::valid_type_name(&stored.identity.schema)
            || !crate::catalog::array_type_names::valid_type_name(&stored.identity.name)
            || crate::catalog::temporary_namespace::is_temporary_schema_name(
                &stored.identity.schema,
            )
        {
            return Err(invalid_definition("durable collation identity"));
        }
        let declared = stored.definition.as_borrowed();
        if let Some(installed) = installed {
            let original = installed.definition;
            if original.locale != declared.locale
                || original.deterministic != declared.deterministic
                || original.encoding != declared.encoding
            {
                return Err(invalid_definition("installed collation declaration"));
            }
        }
        let valid = match declared.locale {
            CollationLocale::DatabaseDefault => i64::from(oid) == super::DEFAULT_COLLATION_OID,
            CollationLocale::Builtin(locale) => {
                declared.deterministic
                    && match locale {
                        "C" => matches!(declared.encoding, -1 | 6),
                        "C.UTF-8" | super::PG_UNICODE_FAST => declared.encoding == 6,
                        _ => false,
                    }
            }
            CollationLocale::Libc { .. } => {
                declared.deterministic && matches!(declared.encoding, -1 | 6)
            }
            CollationLocale::ICU { .. } => declared.encoding == -1,
        };
        if !valid {
            return Err(invalid_definition("collation provider declaration"));
        }
        Ok(())
    }

    fn entry(&self, oid: u32) -> Option<CollationRef<'_>> {
        match self {
            Self::Defined(stored) => Some(CollationRef {
                oid,
                schema: &stored.identity.schema,
                name: &stored.identity.name,
                owner: stored.owner,
                definition: stored.definition.as_borrowed(),
            }),
            Self::Removed => None,
        }
    }
}

fn invalid_definition(detail: &'static str) -> SQLError {
    SQLError::Routine {
        sqlstate: "XX001".into(),
        message: format!("invalid catalog definition: {detail}"),
    }
}

impl CollationDefinitions {
    /// Admit each declaration string into the registry's budget and publish its complete row at once.
    pub fn define(
        &mut self,
        row: CollationRef<'_>,
        cancellation: &uqa_core::CancellationToken,
    ) -> Result<(), SQLError> {
        use super::CollationLocale;
        use uqa_core::memory::Budgeted;
        let control = ProductionControl::new(self.budget(), cancellation, cancellation);
        let mut memory = self.budget().empty_reservation();
        let mut text = |source: &str| -> Result<String, SQLError> {
            let value = control
                .copy_text(source)?
                .into_budgeted()
                .unwrap_or_else(|_| unreachable!("registry mutation has a budget"));
            let (value, lease) = value.into_parts();
            memory.absorb(lease);
            Ok(value)
        };
        let identity = RelationIdentity {
            schema: text(row.schema)?,
            name: text(row.name)?,
        };
        let locale = match row.definition.locale {
            CollationLocale::DatabaseDefault => CollationLocale::DatabaseDefault,
            CollationLocale::Builtin(locale) => CollationLocale::Builtin(text(locale)?),
            CollationLocale::Libc { collate, ctype } => CollationLocale::Libc {
                collate: text(collate)?,
                ctype: text(ctype)?,
            },
            CollationLocale::ICU { locale, rules } => CollationLocale::ICU {
                locale: text(locale)?,
                rules: rules.map(&mut text).transpose()?,
            },
        };
        let definition = CollationDefinition {
            locale,
            deterministic: row.definition.deterministic,
            encoding: row.definition.encoding,
            version: row.definition.version.map(text).transpose()?,
        };
        let value = CollationChange::Defined(StoredCollation {
            identity,
            owner: row.owner,
            definition,
        });
        self.insert_image_entry(
            Budgeted::new(row.oid, self.budget().empty_reservation()),
            Budgeted::new(value, memory),
        )
    }

    pub fn collation(&self, oid: u32) -> Option<CollationRef<'_>> {
        match self.get(&oid) {
            Some(change) => change.entry(oid),
            None => system_collation(i64::from(oid)).map(Into::into),
        }
    }

    pub fn collation_named(
        &self,
        schema: &str,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<CollationRef<'_>>, SQLError> {
        control.check()?;
        let installed = match schema {
            "pg_catalog" => system_collation_named(name),
            _ => None,
        };
        if let Some(entry) = installed.filter(|entry| !self.contains_key(&entry.oid)) {
            return Ok(Some(entry.into()));
        }
        for (&oid, change) in self {
            control.check()?;
            if let Some(entry) = change.entry(oid) {
                if entry.schema == schema && entry.name == name {
                    return Ok(Some(entry));
                }
            }
        }
        Ok(None)
    }

    pub fn collations(&self) -> impl Iterator<Item = CollationRef<'_>> {
        let installed = system_collations()
            .filter(|entry| !self.contains_key(&entry.oid))
            .map(Into::into);
        installed.chain(self.iter().filter_map(|(&oid, change)| change.entry(oid)))
    }
}

impl sealed::Definition for CollationChange {}
impl StoredDefinition<u32> for CollationChange {
    fn is_temporary(&self, _: &u32) -> bool {
        matches!(self, Self::Defined(stored) if crate::catalog::temporary_namespace::is_temporary_schema_name(&stored.identity.schema))
    }

    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        capture_definition_with_control(self, control)
    }
}

#[cfg(test)]
mod tests;
