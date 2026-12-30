//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical relation kinds from `pg_class.relkind` and their `PostgreSQL` diagnostics.

macro_rules! relation_kinds {
    ($($kind:ident => ($code:literal, $singular:literal, $plural:literal)),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum CatalogRelationKind { $($kind),+ }

        impl CatalogRelationKind {
            pub const fn catalog_code(self) -> &'static str {
                match self { $(Self::$kind => $code),+ }
            }

            pub fn from_catalog_code(code: &str) -> Option<Self> {
                match code { $($code => Some(Self::$kind),)+ _ => None }
            }

            /// Diagnostic detail from `errdetail_relkind_not_supported`.
            pub const fn unsupported_detail(self) -> &'static str {
                match self { $(Self::$kind => concat!("This operation is not supported for ", $plural, ".")),+ }
            }

            pub const fn description(self) -> &'static str {
                match self { $(Self::$kind => $singular),+ }
            }

            pub const fn column_description(self) -> &'static str {
                match self { $(Self::$kind => concat!($singular, " column")),+ }
            }

            pub const fn plural(self) -> &'static str {
                match self { $(Self::$kind => $plural),+ }
            }
        }
    };
}

relation_kinds! {
    Table => ("r", "table", "tables"),
    Index => ("i", "index", "indexes"),
    Sequence => ("S", "sequence", "sequences"),
    TOASTTable => ("t", "TOAST table", "TOAST tables"),
    View => ("v", "view", "views"),
    MaterializedView => ("m", "materialized view", "materialized views"),
    CompositeType => ("c", "composite type", "composite types"),
    ForeignTable => ("f", "foreign table", "foreign tables"),
    PartitionedTable => ("p", "partitioned table", "partitioned tables"),
    PartitionedIndex => ("I", "partitioned index", "partitioned indexes"),
}

impl CatalogRelationKind {
    /// `table_open` refuses relations without a table access interface.
    pub const fn cannot_open_as_table(self) -> bool {
        matches!(
            self,
            Self::Index | Self::PartitionedIndex | Self::CompositeType
        )
    }
}

impl From<super::RelationKind> for CatalogRelationKind {
    fn from(kind: super::RelationKind) -> Self {
        kind.catalog_kind(false)
    }
}

/// Resolve the physical kind of the selected, schema-qualified catalog identity.
pub trait RelationKindCatalog {
    fn bound_relation_catalog_kind(
        &self,
        relation: &uqa_core::RelationIdentity,
        kind: super::RelationKind,
    ) -> Result<CatalogRelationKind, crate::SQLError>;
}
