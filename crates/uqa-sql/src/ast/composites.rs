//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Composite type declarations and their bound type references.

use serde::{Deserialize, Serialize};
use uqa_core::{
    memory::{Produced, ProductionControl},
    ValueRetentionError,
};

use super::ColumnType;

/// `CREATE TYPE name AS (attribute type [COLLATE collation], ...)` with attributes in declaration order.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateCompositeType {
    /// Rendered qualified type name, resolved against the creation namespace during execution.
    pub name: String,
    pub attributes: Vec<CompositeAttributeDefinition>,
}

/// One declared attribute. The type is a declaration until execution binds it through the catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompositeAttributeDefinition {
    pub name: String,
    pub ty: ColumnType,
    /// The rendered qualified collation name of an explicit `COLLATE` clause.
    pub collation: Option<String>,
    /// `SETOF type`, which the grammar accepts and `BuildDescForRelation` rejects.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub setof: bool,
}

/// One ADD ATTRIBUTE declaration. Unlike CREATE TYPE, ALTER applies column declaration lowering, including SERIAL.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompositeAttributeAddition {
    pub attribute: CompositeAttributeDefinition,
    pub declaration: super::ColumnDeclaration,
}

/// One DROP ATTRIBUTE action; missing-name handling and dependency behavior remain execution-time decisions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompositeAttributeRemoval {
    pub name: String,
    pub if_exists: bool,
    pub cascade: bool,
}

/// Creation-time positional binding of a stored ROW constructor. Type references use the same canonical-name lifecycle as stored casts; attribute numbers survive additions and dropped slots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompositeRowBinding {
    pub ty: String,
    pub attributes: Vec<i16>,
    /// Physical width and cast syntax captured before the descriptor can change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<CompositeRowLayout>,
    /// Types of the admitted arguments; absent only in predecessor definitions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_types: Option<Vec<ColumnType>>,
}

impl CompositeRowBinding {
    pub(crate) fn physical_width(&self, arguments: usize) -> Option<i16> {
        let width = self.layout?.width;
        (width >= 0
            && self.valid_positions(arguments)
            && self.attributes.last().is_none_or(|last| *last <= width))
        .then_some(width)
    }

    pub(crate) fn valid_positions(&self, arguments: usize) -> bool {
        self.attributes.len() == arguments
            && self.attributes.first().is_none_or(|first| *first > 0)
            && self.attributes.windows(2).all(|pair| pair[0] < pair[1])
    }

    pub(crate) fn retire_step(&mut self) -> bool {
        let Some(types) = self.argument_types.as_mut() else {
            return true;
        };
        let Some(last) = types.last_mut() else {
            return true;
        };
        if last.retire_step() {
            types.pop();
        }
        false
    }
}

/// Definition-time layout of a typed ROW, including positions that were already dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompositeRowLayout {
    pub width: i16,
    pub implicit: bool,
}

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
        match crate::type_resolution::base_type(self) {
            Self::Composite(reference) => Some(reference),
            _ => None,
        }
    }
}
