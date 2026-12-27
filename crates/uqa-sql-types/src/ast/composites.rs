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

use super::ColumnType;
/// A composite type bound by catalog identity: a standalone composite type or the row type of a relation. The schema and name are the catalog's current names; equality compares the type identity only.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompositeTypeReference {
    pub schema: String,
    pub name: String,
    /// The row type's `pg_type` OID.
    pub oid: u32,
    pub array_oid: u32,
    /// The `pg_class` OID of the relation that describes the attributes (`pg_type.typrelid`).
    pub relation_oid: u32,
}

impl PartialEq for CompositeTypeReference {
    fn eq(&self, other: &Self) -> bool {
        self.oid == other.oid
    }
}

impl Eq for CompositeTypeReference {}

impl CompositeTypeReference {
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
                relation_oid: self.relation_oid,
            },
            control.combine(schema_memory, name_memory),
        )
    }
}

impl ColumnType {
    /// The named tuple that supplies this value's physical attributes. A domain
    /// retains its own identity for coercion, constraints and whole-row results.
    pub fn composite_reference(&self) -> Option<&CompositeTypeReference> {
        match super::base::base_type(self) {
            Self::Composite(reference) => Some(reference),
            _ => None,
        }
    }
}
