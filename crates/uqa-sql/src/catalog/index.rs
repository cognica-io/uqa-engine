//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::ast::{ColumnDef, ColumnType, Expr, IndexColumnOrder, IndexKey};

/// The SQL type and collation selected for one index attribute.
#[derive(Clone, Copy)]
pub struct IndexKeyMetadata<'a> {
    pub ty: Option<&'a ColumnType>,
    pub collation_oid: Option<u32>,
}

impl<'a> IndexKeyMetadata<'a> {
    pub fn from_declaration(
        source_name: Option<&str>,
        key_type: Option<&'a ColumnType>,
        order: Option<&IndexColumnOrder>,
        columns: &'a [ColumnDef],
    ) -> Self {
        let source = source_name.and_then(|name| columns.iter().find(|column| column.name == name));
        Self {
            ty: key_type.or_else(|| source.map(|column| &column.ty)),
            collation_oid: order
                .and_then(|order| order.collation_oid)
                .or_else(|| source.and_then(|column| column.collation_oid)),
        }
    }
}

/// Index attributes whose equality can depend on a collation provider. Installed deterministic collations compare distinct byte strings as distinct, even when their sort weights are equal. An omitted trailing attribute has bytewise equality.
#[derive(Clone, Debug, Default)]
pub struct IndexKeyCollations(Vec<Option<u32>>);

impl IndexKeyCollations {
    pub fn from_declaration(
        keys: &[IndexKey],
        types: &[ColumnType],
        order: &[IndexColumnOrder],
        columns: &[ColumnDef],
    ) -> Self {
        let mut selections = Vec::new();
        for (position, key) in keys.iter().enumerate() {
            let attribute = IndexKeyMetadata::from_declaration(
                key.column(),
                types.get(position),
                order.get(position),
                columns,
            );
            let Some(oid) = attribute
                .collation_oid
                .and_then(|oid| super::collations::comparison_collation(attribute.ty, oid))
            else {
                continue;
            };
            if super::collations::system_collation(i64::from(oid))
                .is_some_and(|entry| entry.definition.deterministic)
            {
                continue;
            }
            selections.resize(position, None);
            selections.push(Some(oid));
        }
        Self(selections)
    }

    pub fn get(&self, position: usize) -> Option<u32> {
        self.0.get(position).copied().flatten()
    }

    pub fn selected(&self) -> impl Iterator<Item = (usize, u32)> + '_ {
        self.0
            .iter()
            .enumerate()
            .filter_map(|(position, oid)| oid.map(|oid| (position, oid)))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexDefinition {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<IndexCatalogIdentity>,
    #[serde(default, skip_serializing_if = "IndexRelationships::is_empty")]
    pub relationships: IndexRelationships,
    #[serde(default)]
    pub included_columns: Vec<String>,
    #[serde(default)]
    pub column_order: Vec<crate::ast::IndexColumnOrder>,
    #[serde(default)]
    pub key_names: Vec<String>,
    #[serde(default)]
    pub key_types: Vec<crate::ast::ColumnType>,
    #[serde(default)]
    pub predicate: Option<Box<Expr>>,
    pub unique: bool,
    pub nulls_not_distinct: bool,
}

/// The index address and physical namespace survive SQL name changes. Legacy conversion retains the original physical key without rebuilding postings or evaluating stored expressions.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexCatalogIdentity {
    pub identity: uqa_core::catalog_identity::CatalogObjectIdentity,
    pub table_object_id: [u8; 16],
    pub physical_key: String,
}

pub mod identity;
pub mod lookup;
pub mod native;

mod relationships;
pub use relationships::{
    can_attach_index, same_index_keys, same_index_predicate, IndexAttachmentShape,
    IndexRelationships,
};

mod enforced_key;
pub use enforced_key::{referenceable_keys, EnforcedKey};

pub mod operator_classes;
pub mod operator_families;
mod output;
pub mod stored;
pub mod system;
pub use output::format_key_value;
