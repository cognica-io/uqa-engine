//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical relation kinds from `pg_class.relkind` and their `PostgreSQL` diagnostics.

macro_rules! relation_kinds {
    ($($kind:ident => ($code:literal, $plural:literal)),+ $(,)?) => {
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

            pub const fn plural(self) -> &'static str {
                match self { $(Self::$kind => $plural),+ }
            }
        }
    };
}

relation_kinds! {
    Table => ("r", "tables"),
    Index => ("i", "indexes"),
    Sequence => ("S", "sequences"),
    TOASTTable => ("t", "TOAST tables"),
    View => ("v", "views"),
    MaterializedView => ("m", "materialized views"),
    CompositeType => ("c", "composite types"),
    ForeignTable => ("f", "foreign tables"),
    PartitionedTable => ("p", "partitioned tables"),
    PartitionedIndex => ("I", "partitioned indexes"),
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
