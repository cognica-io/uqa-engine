//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A single-row catalog addressed by SQL identifier and bearing a catalog OID.

use super::{sealed, DefinitionRegistry, StoredDefinition};
use crate::{
    ast::stored_input::invalid, plan::copy::capture_stored_with_control,
    schema::constraint_metadata::CatalogOidClass, SQLError,
};
use std::num::NonZeroU32;
use uqa_core::{
    memory::{MemoryBudget, Produced, ProductionControl},
    CancellationToken,
};

macro_rules! named_record {
    ($row:ty, $class:ident) => {
        named_record!($row, $class, crate::catalog::name::valid_stored_identifier);
    };
    ($row:ty, $class:ident, $valid:path) => {
        impl $row {
            pub fn valid_name(name: &str) -> bool {
                $valid(name)
            }

            pub fn to_catalog_record(&self) -> Result<String, SQLError> {
                serde_json::to_string(self).map_err(|error| {
                    SQLError::Internal(format!(
                        "serialize {}: {error}",
                        CatalogOidClass::$class.label()
                    ))
                })
            }

            pub fn from_catalog_record(
                name: &str,
                text: &str,
                memory: &MemoryBudget,
                original: &CancellationToken,
                invoking: &CancellationToken,
            ) -> Result<Produced<Self>, SQLError> {
                let row = Self::decode_record(text, memory, original, invoking)?;
                if !Self::valid_name(name) {
                    return Err(invalid().into());
                }
                row.validate_record(&ProductionControl::new(memory, original, invoking))?;
                Ok(row)
            }
        }

        impl DefinitionRegistry<String, $row> {
            pub fn by_oid(&self, oid: u32) -> Option<(&str, &$row)> {
                self.iter()
                    .find(|(_, row)| row.oid.get() == oid)
                    .map(|(name, row)| (name.as_str(), row))
            }

            pub fn read_catalog_record(
                &mut self,
                name: &str,
                text: &str,
                memory: &MemoryBudget,
                original: &CancellationToken,
                invoking: &CancellationToken,
            ) -> Result<NonZeroU32, SQLError> {
                let row = <$row>::from_catalog_record(name, text, memory, original, invoking)?;
                let oid = row.oid;
                self.insert_named_record(
                    name,
                    row,
                    &ProductionControl::new(memory, original, invoking),
                )?;
                Ok(oid)
            }
        }

        impl sealed::Definition for $row {}
        impl StoredDefinition for $row {
            fn is_temporary(&self, _: &str) -> bool {
                false
            }

            fn copy_definition(
                &self,
                control: &ProductionControl<'_>,
            ) -> Result<Produced<Self>, SQLError> {
                capture_stored_with_control(self, control)
            }
        }
    };
}

named_record!(crate::catalog::extensions::StoredExtension, Extension);
named_record!(
    crate::catalog::extensions::StoredModelInstance,
    ModelInstance,
    crate::catalog::extensions::StoredModelInstance::valid_key
);
named_record!(
    crate::catalog::extensions::StoredModelStatistics,
    ModelStatistics,
    crate::catalog::extensions::StoredModelStatistics::valid_key
);
named_record!(crate::catalog::publications::StoredPublication, Publication);
named_record!(
    crate::catalog::subscriptions::StoredSubscription,
    Subscription
);
