//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Type and language identities and the optional native routines of a `pg_transform` row.

#[cfg(test)]
mod tests;

use super::{
    dependencies::{ObjectAddress, LANGUAGE_CLASS, PROCEDURE_CLASS, TRANSFORM_CLASS, TYPE_CLASS},
    named_definitions::{
        sealed, CapturedDefinitions, DefinitionKey, DefinitionRegistry, StoredDefinition,
    },
};
use crate::SQLError;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use uqa_core::memory::{Produced, ProductionControl};

pub type Transforms = DefinitionRegistry<TransformKey, Transform>;
pub type CapturedTransforms = CapturedDefinitions<TransformKey, Transform>;

#[derive(Clone, Copy)]
pub enum TransformDirection {
    FromSQL,
    ToSQL,
}

/// The `pg_proc` properties checked when binding a transform to an already resolved routine.
pub struct TransformFunction<'a> {
    pub return_type: i64,
    pub argument_types: &'a [i64],
    pub volatile: bool,
    pub normal: bool,
    pub returns_set: bool,
}

impl TransformFunction<'_> {
    /// Check the return type before the common function properties, as `CREATE TRANSFORM` does.
    pub fn validate(
        &self,
        direction: TransformDirection,
        type_oid: NonZeroU32,
    ) -> Result<(), SQLError> {
        use super::type_metadata::INTERNAL_OID;
        let error = match direction {
            TransformDirection::FromSQL if self.return_type != INTERNAL_OID => {
                "return data type of FROM SQL function must be internal"
            }
            TransformDirection::ToSQL if self.return_type != i64::from(type_oid.get()) => {
                "return data type of TO SQL function must be the transform data type"
            }
            _ if self.volatile => "transform function must not be volatile",
            _ if !self.normal => "transform function must be a normal function",
            _ if self.returns_set => "transform function must not return a set",
            _ if self.argument_types.len() != 1 => "transform function must take one argument",
            _ if self.argument_types != [INTERNAL_OID] => {
                "first argument of transform function must be type internal"
            }
            _ => return Ok(()),
        };
        Err(SQLError::Routine {
            sqlstate: "42P17".into(),
            message: error.into(),
        })
    }
}

/// One transform can be registered for a given type in each procedural language.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransformKey {
    pub type_oid: NonZeroU32,
    pub language_oid: NonZeroU32,
}

impl TransformKey {
    pub fn new(type_oid: u32, language_oid: u32) -> Option<Self> {
        Some(Self {
            type_oid: NonZeroU32::new(type_oid)?,
            language_oid: NonZeroU32::new(language_oid)?,
        })
    }
}

/// The grammar requires at least one implementation. Missing directions have OID zero in the SQL catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransformRoutines {
    #[serde(rename = "FromSql")]
    FromSQL(NonZeroU32),
    #[serde(rename = "ToSql")]
    ToSQL(NonZeroU32),
    Both {
        from_sql: NonZeroU32,
        to_sql: NonZeroU32,
    },
}

impl TransformRoutines {
    pub fn from_oids(from_sql: u32, to_sql: u32) -> Option<Self> {
        match (NonZeroU32::new(from_sql), NonZeroU32::new(to_sql)) {
            (Some(from_sql), Some(to_sql)) => Some(Self::Both { from_sql, to_sql }),
            (Some(from_sql), None) => Some(Self::FromSQL(from_sql)),
            (None, Some(to_sql)) => Some(Self::ToSQL(to_sql)),
            (None, None) => None,
        }
    }

    pub fn oids(self) -> (u32, u32) {
        match self {
            Self::Both { from_sql, to_sql } => (from_sql.get(), to_sql.get()),
            Self::FromSQL(from_sql) => (from_sql.get(), 0),
            Self::ToSQL(to_sql) => (0, to_sql.get()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transform {
    pub oid: NonZeroU32,
    pub routines: TransformRoutines,
    pub temporary: bool,
}

/// Resolved identities and durable eligibility after type, language and routine checks.
pub struct BoundTransform {
    pub key: TransformKey,
    pub routines: TransformRoutines,
    pub temporary: bool,
}

impl Transforms {
    /// Resolve a routine's stored transform type to the dependency selected in its language.
    pub fn routine_dependency(
        &self,
        routine: &crate::ast::CreateFunction,
        type_oid: u32,
    ) -> Result<ObjectAddress, SQLError> {
        routine
            .language
            .oid()
            .and_then(|language| TransformKey::new(type_oid, language))
            .and_then(|key| self.get(&key))
            .map(|row| ObjectAddress::whole(TRANSFORM_CLASS, row.oid.get()))
            .ok_or_else(|| {
                SQLError::Internal(format!(
                    "routine {} references a missing transform for type {type_oid} in language {}",
                    routine.name, routine.language
                ))
            })
    }

    pub async fn validate_routine_dependencies(
        &self,
        routine: &crate::ast::CreateFunction,
        control: &ProductionControl<'_>,
        work: &mut (impl super::CatalogWork + Send),
    ) -> Result<(), SQLError> {
        for &type_oid in &routine.transform_type_oids {
            control.check()?;
            work.checkpoint().await?;
            self.routine_dependency(routine, type_oid)?;
        }
        Ok(())
    }

    /// Allocate an OID once on insertion. Replacement keeps that identity and replaces both directions.
    pub fn define(
        &mut self,
        definition: BoundTransform,
        replace: bool,
        type_name: &str,
        language: &str,
        allocate_oid: impl FnOnce() -> Result<u32, SQLError>,
    ) -> Result<Transform, SQLError> {
        let oid = match self.get(&definition.key) {
            Some(previous) if replace => previous.oid,
            Some(_) => {
                return Err(SQLError::Routine {
                    sqlstate: "42710".into(),
                    message: format!(
                        "transform for type {type_name} language \"{language}\" already exists"
                    ),
                })
            }
            None => NonZeroU32::new(allocate_oid()?)
                .ok_or_else(|| SQLError::Internal("allocated zero transform OID".into()))?,
        };
        let row = Transform {
            oid,
            routines: definition.routines,
            temporary: definition.temporary,
        };
        self.insert(definition.key, row)?;
        Ok(row)
    }
}

impl Transform {
    /// The five OID fields, ordered as in the SQL catalog.
    pub fn catalog_oids(self, key: TransformKey) -> [u32; 5] {
        let (from_sql, to_sql) = self.routines.oids();
        [
            self.oid.get(),
            key.type_oid.get(),
            key.language_oid.get(),
            from_sql,
            to_sql,
        ]
    }

    pub fn from_durable_oids(fields: [u32; 5]) -> Option<(TransformKey, Self)> {
        let [oid, type_oid, language_oid, from_sql, to_sql] = fields;
        Some((
            TransformKey::new(type_oid, language_oid)?,
            Self {
                oid: NonZeroU32::new(oid)?,
                routines: TransformRoutines::from_oids(from_sql, to_sql)?,
                temporary: false,
            },
        ))
    }

    /// The dependency graph applies its existing pinned-object and duplicate-edge rules.
    pub fn references(self, key: TransformKey) -> impl Iterator<Item = ObjectAddress> {
        let (from_sql, to_sql) = self.routines.oids();
        [
            (TYPE_CLASS, key.type_oid.get()),
            (LANGUAGE_CLASS, key.language_oid.get()),
            (PROCEDURE_CLASS, from_sql),
            (PROCEDURE_CLASS, to_sql),
        ]
        .into_iter()
        .filter(|(_, oid)| *oid != 0)
        .map(|(class, oid)| ObjectAddress::whole(class, oid))
    }
}

impl sealed::Key for TransformKey {}
impl DefinitionKey for TransformKey {
    type View = Self;

    fn payload_bytes(&self) -> usize {
        0
    }
}

impl sealed::Definition for Transform {}
impl StoredDefinition<TransformKey> for Transform {
    fn is_temporary(&self, _: &TransformKey) -> bool {
        self.temporary
    }

    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        Ok(control.finish(*self, control.empty_reservation())?)
    }
}
