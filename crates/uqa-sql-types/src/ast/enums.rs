//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use serde::{Deserialize, Serialize};
use uqa_core::{
    memory::{Produced, ProductionControl},
    ValueRetentionError,
};

/// A user-defined enum type bound by catalog identity. The schema and name are the catalog's current names; equality compares the type identity only.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnumTypeReference {
    pub schema: String,
    pub name: String,
    pub oid: u32,
    pub array_oid: u32,
}

impl PartialEq for EnumTypeReference {
    fn eq(&self, other: &Self) -> bool {
        self.oid == other.oid
    }
}

impl Eq for EnumTypeReference {}

impl EnumTypeReference {
    /// Copy the owned catalog names under the production reservation; the identities are inline.
    pub fn clone_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>, ValueRetentionError> {
        let schema = control.copy_text(&self.schema)?;
        let name = control.copy_text(&self.name)?;
        let (schema, schema_memory) = schema.into_parts();
        let (name, name_memory) = name.into_parts();
        control.finish(
            Self {
                schema,
                name,
                oid: self.oid,
                array_oid: self.array_oid,
            },
            control.combine(schema_memory, name_memory),
        )
    }
}
