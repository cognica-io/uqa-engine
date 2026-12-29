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
    pub array_dimensions: i16,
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
            array_dimensions: source.map_or(0, |c| c.array_dimensions),
            collation_oid: order
                .and_then(|order| order.collation_oid)
                .or_else(|| source.and_then(|column| column.collation_oid)),
        }
    }
}

impl super::collations::KeyCollations {
    pub fn from_declaration(
        keys: &[IndexKey],
        types: &[ColumnType],
        order: &[IndexColumnOrder],
        columns: &[ColumnDef],
    ) -> Self {
        let mut selections = Self::default();
        for (position, key) in keys.iter().enumerate() {
            let attribute = IndexKeyMetadata::from_declaration(
                key.column(),
                types.get(position),
                order.get(position),
                columns,
            );
            selections.select(position, attribute.ty, attribute.collation_oid);
        }
        selections
    }
}

/// Durable states of one index incarnation. During concurrent publication a live index can receive writes before it can answer reads. During retirement the same ordering is reversed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "u8", into = "u8")]
#[repr(u8)]
pub enum IndexState {
    Building,
    Ready,
    #[default]
    Valid,
    Dead,
}

impl IndexState {
    pub const fn valid(&self) -> bool {
        matches!(self, Self::Valid)
    }

    pub const fn ready(self) -> bool {
        matches!(self, Self::Ready | Self::Valid)
    }

    pub const fn live(self) -> bool {
        !matches!(self, Self::Dead)
    }
}

impl From<IndexState> for u8 {
    fn from(state: IndexState) -> Self {
        state as Self
    }
}

impl TryFrom<u8> for IndexState {
    type Error = &'static str;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        [Self::Building, Self::Ready, Self::Valid, Self::Dead]
            .into_iter()
            .find(|state| u8::from(*state) == value)
            .ok_or("invalid index state")
    }
}

// The Serde sequence layout, the controlled decoder and the metadata
// projection share the same field order. Append optional fields at the end.
macro_rules! index_definition {
    ($($(#[$attr:meta])* $field:ident => $name:ident: $ty:ty,)+) => {
        #[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct IndexDefinition {
            $($(#[$attr])* pub $name: $ty,)+
        }

        #[derive(Clone, Copy)]
        enum IndexField { $($field,)+ }

        impl IndexField {
            const ORDER: &'static [Self] = &[$(Self::$field,)+];
            const NAMES: &'static [&'static str] = &[$(stringify!($name),)+];
            const REQUIRED: u16 = (1 << Self::Unique as u16) | (1 << Self::NullsNotDistinct as u16);
        }
    };
}

index_definition! {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    Catalog => catalog: Option<IndexCatalogIdentity>,
    #[serde(default, skip_serializing_if = "IndexRelationships::is_empty")]
    Relationships => relationships: IndexRelationships,
    #[serde(default)]
    IncludedColumns => included_columns: Vec<String>,
    #[serde(default)]
    ColumnOrder => column_order: Vec<crate::ast::IndexColumnOrder>,
    #[serde(default)]
    KeyNames => key_names: Vec<String>,
    #[serde(default)]
    KeyTypes => key_types: Vec<crate::ast::ColumnType>,
    #[serde(default)]
    Predicate => predicate: Option<Box<Expr>>,
    Unique => unique: bool,
    NullsNotDistinct => nulls_not_distinct: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    Clustered => clustered: bool,
    /// A new index starts with its own OID as the storage address. REINDEX changes storage without changing the index's identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    FileNode => file_node: Option<std::num::NonZeroU32>,
    #[serde(default, skip_serializing_if = "IndexState::valid")]
    State => state: IndexState,
}

impl IndexDefinition {
    /// Catalog names in index attribute order, including INCLUDE columns.
    pub fn attribute_names(&self, keys: &[IndexKey]) -> std::borrow::Cow<'_, [String]> {
        crate::schema::indexes::keys::declared_attribute_names(
            &self.key_names,
            keys,
            &self.included_columns,
        )
    }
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
    IndexRelationships, PartitionIndexMatch,
};

mod enforced_key;
pub use enforced_key::{referenceable_keys, EnforcedKey};

pub mod operator_classes;
pub mod operator_families;
mod output;
pub mod stored;
pub mod system;
pub use output::format_key_value;
