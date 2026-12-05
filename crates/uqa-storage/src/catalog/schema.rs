//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use serde::{Deserialize, Deserializer, Serialize, Serializer};
pub mod input;
pub mod load;
use uqa_core::catalog_schema::SchemaRow as LegacySchemaRow;
pub use uqa_core::catalog_schema::{
    BoundSchemaRow, SchemaACLEntry, SchemaPrivileges, SchemaTupleIdentity,
};

/// A catalog read distinguishes old names from already captured role identities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaRow {
    Bound(BoundSchemaRow),
    Legacy(LegacySchemaRow),
}

impl SchemaRow {
    pub fn name(&self) -> &str {
        match self {
            Self::Bound(row) => &row.name,
            Self::Legacy(row) => &row.name,
        }
    }

    pub fn legacy(name: impl Into<String>) -> Self {
        Self::Legacy(LegacySchemaRow::legacy(name))
    }

    pub fn bootstrap(name: impl Into<String>) -> Self {
        Self::Bound(BoundSchemaRow::bootstrap(name))
    }
}

impl From<BoundSchemaRow> for SchemaRow {
    fn from(row: BoundSchemaRow) -> Self {
        Self::Bound(row)
    }
}

/// The format marker describes the identity data actually retained by a namespace.
fn bound_format(tuple: Option<SchemaTupleIdentity>) -> Result<u32, &'static str> {
    match tuple {
        None => Ok(1),
        Some(tuple) if !tuple.is_valid() => Err("invalid schema catalog tuple identity"),
        Some(tuple) => Ok(if tuple.location.is_some() { 3 } else { 2 }),
    }
}

fn read_format(version: Option<u64>, has_tuple: bool) -> Result<u32, &'static str> {
    match version {
        Some(1) if has_tuple => Err("legacy schema security contains a tuple identity"),
        Some(1) => Ok(1),
        Some(2) => Ok(2),
        Some(3) => Ok(3),
        _ => Err("unsupported schema security format"),
    }
}

fn validate_format(version: u32, tuple: Option<SchemaTupleIdentity>) -> Result<(), &'static str> {
    if version == bound_format(tuple)? {
        Ok(())
    } else {
        Err("invalid schema catalog tuple identity")
    }
}

impl Serialize for SchemaRow {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Bound<'a> {
            schema_security_format: u32,
            #[serde(flatten)]
            row: &'a BoundSchemaRow,
        }
        match self {
            Self::Legacy(row) => row.serialize(serializer),
            Self::Bound(row) => Bound {
                schema_security_format: bound_format(row.tuple)
                    .map_err(serde::ser::Error::custom)?,
                row,
            }
            .serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for SchemaRow {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let value = serde_json::Value::deserialize(deserializer)?;
        if let Some(version) = value.get("schema_security_format") {
            let version = read_format(version.as_u64(), value.get("tuple").is_some())
                .map_err(D::Error::custom)?;
            let row: BoundSchemaRow = serde_json::from_value(value).map_err(D::Error::custom)?;
            validate_format(version, row.tuple).map_err(D::Error::custom)?;
            Ok(Self::Bound(row))
        } else {
            if value.get("tuple").is_some() {
                return Err(D::Error::custom(
                    "schema tuple identity has no format marker",
                ));
            }
            serde_json::from_value(value)
                .map(Self::Legacy)
                .map_err(D::Error::custom)
        }
    }
}

#[cfg(test)]
mod tests;
