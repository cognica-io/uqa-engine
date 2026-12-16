//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog data for a completed host base type. The owning type record
//! retains its original shell identity during completion.

use crate::{catalog::extensions::TypeFunction, SQLError};
use serde::{Deserialize, Serialize};

mod image;
mod layout;
pub(crate) use image::TypeFields;
mod hooks;
pub use hooks::BaseTypeHook;
pub use layout::{BaseTypeLayout, TypeAlignment, TypeStorage};

fn error(sqlstate: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: sqlstate.into(),
        message: message.into(),
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypeProcedure {
    pub oid: u32,
    pub object_id: [u8; 16],
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseTypeIO {
    pub input: TypeProcedure,
    pub output: TypeProcedure,
    pub receive: Option<TypeProcedure>,
    pub send: Option<TypeProcedure>,
}

impl crate::ast::BaseTypeReference {
    pub fn receive_procedure(&self) -> Result<TypeProcedure, SQLError> {
        self.metadata.io.receive.ok_or_else(|| {
            error(
                "42883",
                format!("no binary input function available for type {}", self.name),
            )
        })
    }

    pub fn send_procedure(&self) -> Result<TypeProcedure, SQLError> {
        self.metadata.io.send.ok_or_else(|| {
            error(
                "42883",
                format!("no binary output function available for type {}", self.name),
            )
        })
    }
}

impl BaseTypeIO {
    pub fn procedures(self) -> impl Iterator<Item = (TypeFunction, TypeProcedure)> {
        [
            (TypeFunction::Input, Some(self.input)),
            (TypeFunction::Output, Some(self.output)),
            (TypeFunction::Receive, self.receive),
            (TypeFunction::Send, self.send),
        ]
        .into_iter()
        .filter_map(|(op, selected)| Some((op, selected?)))
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseTypeHooks {
    pub modifier_input: u32,
    pub modifier_output: u32,
    pub analyze: u32,
    pub subscript: u32,
    pub element: u32,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "TypeFields", into = "TypeFields")]
pub struct BaseTypeMetadata {
    pub hooks: BaseTypeHooks,
    pub array_oid: u32,
    pub io: BaseTypeIO,
    pub layout: BaseTypeLayout,
    pub collation_oid: u32,
    pub category: u8,
    pub preferred: bool,
    pub delimiter: u8,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseTypeDefinition {
    pub array_name: String,
    pub metadata: BaseTypeMetadata,
    pub default: Option<String>,
}

impl BaseTypeMetadata {
    #[must_use]
    pub fn routine_oids(self) -> super::type_metadata::PgTypeRoutineOids {
        let io = self.io;
        super::type_metadata::PgTypeRoutineOids {
            input: i64::from(io.input.oid),
            output: i64::from(io.output.oid),
            receive: io.receive.map_or(0, |f| i64::from(f.oid)),
            send: io.send.map_or(0, |f| i64::from(f.oid)),
            modifier_input: i64::from(self.hooks.modifier_input),
            modifier_output: i64::from(self.hooks.modifier_output),
            analyze: i64::from(self.hooks.analyze),
        }
    }

    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        use super::{oids::FIRST_NORMAL_OBJECT_ID, type_metadata::ARRAY_SUBSCRIPT_HANDLER};
        if self.array_oid < FIRST_NORMAL_OBJECT_ID
            || !Self::valid_category(self.category)
            || self.hooks.modifier_input == 0 && self.hooks.modifier_output != 0
            || i64::from(self.hooks.subscript) == ARRAY_SUBSCRIPT_HANDLER
            || self.hooks.element != 0 && self.hooks.subscript == 0
        {
            return Err("invalid base type attributes");
        }
        self.layout
            .validate()
            .map_err(|_| "invalid base type layout")?;
        for (_, procedure) in self.io.procedures() {
            if procedure.oid < FIRST_NORMAL_OBJECT_ID || procedure.object_id == [0; 16] {
                return Err("invalid type procedure identity");
            }
        }
        Ok(())
    }

    #[must_use]
    pub const fn valid_category(value: u8) -> bool {
        value.is_ascii_graphic() || value == b' '
    }

    pub fn procedure_oids(self) -> impl Iterator<Item = u32> {
        self.io.procedures().map(|(_, proc)| proc.oid).chain(
            [
                self.hooks.modifier_input,
                self.hooks.modifier_output,
                self.hooks.analyze,
                self.hooks.subscript,
            ]
            .into_iter()
            .filter(|oid| *oid != 0),
        )
    }
}

#[cfg(test)]
pub(crate) mod tests;
