//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Declared SQL storage attributes are independent of the host's portable wire format.
//! A pass-by-value declaration describes a SQL datum, never an address in a package.

use crate::{
    ast::{DefinitionOption, DefinitionOptionValue},
    catalog::type_metadata,
    ColumnType, SQLError,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseTypeLayout {
    pub length: i16,
    pub by_value: bool,
    pub alignment: TypeAlignment,
    pub storage: TypeStorage,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum TypeAlignment {
    Char,
    Short,
    Integer,
    Double,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum TypeStorage {
    Plain,
    External,
    Extended,
    Main,
}

impl TypeAlignment {
    pub(crate) fn from_catalog(code: u8) -> Option<Self> {
        [Self::Char, Self::Short, Self::Integer, Self::Double]
            .into_iter()
            .find(|kind| kind.catalog_name().as_bytes() == [code])
    }

    #[must_use]
    pub const fn catalog_name(self) -> &'static str {
        match self {
            Self::Char => "c",
            Self::Short => "s",
            Self::Integer => "i",
            Self::Double => "d",
        }
    }

    pub fn parse(name: &str) -> Result<Self, SQLError> {
        match name.to_ascii_lowercase().as_str() {
            "char" | "pg_catalog.bpchar" => Ok(Self::Char),
            "int2" | "pg_catalog.int2" => Ok(Self::Short),
            "int4" | "pg_catalog.int4" => Ok(Self::Integer),
            "double" | "float8" | "pg_catalog.float8" => Ok(Self::Double),
            _ => Err(super::error(
                "22023",
                format!("alignment \"{name}\" not recognized"),
            )),
        }
    }

    fn by_value(length: i16) -> Result<Self, SQLError> {
        let scalar = match usize::try_from(length).ok() {
            Some(size) if size == size_of::<u8>() => Self::Char,
            Some(size) if size == size_of::<i16>() => Self::Short,
            Some(size) if size == size_of::<i32>() => Self::Integer,
            Some(size) if size == size_of::<u64>() => Self::Double,
            _ => {
                return Err(invalid(format!(
                    "internal size {length} is invalid for passed-by-value type"
                )))
            }
        };
        Ok(scalar)
    }
}

impl TypeStorage {
    pub(crate) fn from_catalog(code: u8) -> Option<Self> {
        [Self::Plain, Self::External, Self::Extended, Self::Main]
            .into_iter()
            .find(|kind| kind.catalog_name().as_bytes() == [code])
    }

    #[must_use]
    pub const fn catalog_name(self) -> &'static str {
        match self {
            Self::Plain => "p",
            Self::External => "e",
            Self::Extended => "x",
            Self::Main => "m",
        }
    }

    pub fn parse(name: &str) -> Result<Self, SQLError> {
        match name.to_ascii_lowercase().as_str() {
            "plain" => Ok(Self::Plain),
            "external" => Ok(Self::External),
            "extended" => Ok(Self::Extended),
            "main" => Ok(Self::Main),
            _ => Err(super::error(
                "22023",
                format!("storage \"{name}\" not recognized"),
            )),
        }
    }
}

fn invalid(message: impl Into<String>) -> SQLError {
    super::error("42P17", message)
}

impl Default for BaseTypeLayout {
    fn default() -> Self {
        Self {
            length: Self::VARIABLE,
            by_value: false,
            alignment: TypeAlignment::Integer,
            storage: TypeStorage::Plain,
        }
    }
}

impl BaseTypeLayout {
    pub const VARIABLE: i16 = -1;
    pub const CSTRING: i16 = -2;

    pub fn like(ty: &ColumnType) -> Result<Self, SQLError> {
        let align = type_metadata::pg_type_align(ty);
        let storage = type_metadata::pg_type_storage(ty);
        Ok(Self {
            length: i16::try_from(type_metadata::pg_type_len(ty))
                .map_err(|_| SQLError::Internal("invalid catalog type length".into()))?,
            by_value: type_metadata::pg_type_by_value(ty),
            alignment: TypeAlignment::from_catalog(align.as_bytes()[0])
                .ok_or_else(|| SQLError::Internal(format!("invalid catalog alignment {align}")))?,
            storage: TypeStorage::from_catalog(storage.as_bytes()[0])
                .ok_or_else(|| SQLError::Internal(format!("invalid catalog storage {storage}")))?,
        })
    }

    pub fn parse_length(option: &DefinitionOption) -> Result<i16, SQLError> {
        let text = option.text()?;
        match &option.value {
            // The parser supplies a signed integer. DefineType assigns it to a signed 16-bit catalog field before validating the layout.
            Some(DefinitionOptionValue::Integer(value)) => {
                let [low, high, ..] = value.to_le_bytes();
                Ok(i16::from_le_bytes([low, high]))
            }
            Some(DefinitionOptionValue::Float(_)) => Err(super::error(
                "42601",
                format!("{} requires an integer value", option.name),
            )),
            _ if text.eq_ignore_ascii_case("variable") => Ok(Self::VARIABLE),
            _ => Err(super::error(
                "42601",
                format!("invalid argument for {}: \"{text}\"", option.name),
            )),
        }
    }

    pub fn validate(self) -> Result<(), SQLError> {
        let length = self.length;
        let align = self.alignment.catalog_name();
        if length <= 0 && !matches!(length, Self::VARIABLE | Self::CSTRING) {
            return Err(invalid(format!("invalid type internal size {length}")));
        }
        if self.by_value {
            if TypeAlignment::by_value(length)? != self.alignment {
                return Err(invalid(format!(
                    "alignment \"{align}\" is invalid for passed-by-value type of size {length}"
                )));
            }
        } else if (length == Self::VARIABLE
            && !matches!(
                self.alignment,
                TypeAlignment::Integer | TypeAlignment::Double
            ))
            || (length == Self::CSTRING && self.alignment != TypeAlignment::Char)
        {
            return Err(invalid(format!(
                "alignment \"{align}\" is invalid for variable-length type"
            )));
        }
        if self.storage != TypeStorage::Plain && length != Self::VARIABLE {
            return Err(invalid("fixed-size types must have storage PLAIN"));
        }
        Ok(())
    }
}
