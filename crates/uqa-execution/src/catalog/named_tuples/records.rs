//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Storage adapters for identifier-keyed SQL records using the same tuple codec.

macro_rules! stored_rows {
    ($family:ident, $registry:ident, $row:ident, $input:ident, $class:ident, $prefix:literal) => {
        use crate::catalog::named_tuples::{self, NamedRow};
        use std::num::NonZeroU32;
        use uqa_core::{memory::MemoryBudget, CancellationToken};
        use uqa_sql::{
            catalog::$family::{$registry, $row},
            schema::constraint_metadata::CatalogOidClass,
            SQLError,
        };
        use uqa_storage::{read_control::StorageReadControl, CatalogFacade, StorageBackendResult};

        pub type $input = named_tuples::NamedCatalogInput<$row>;

        impl NamedRow for $row {
            type Key = String;
            const PREFIX: &'static str = $prefix;
            const CLASS: CatalogOidClass = CatalogOidClass::$class;
            fn valid_name(name: &str) -> bool {
                Self::valid_name(name)
            }
            fn oid(&self) -> NonZeroU32 {
                self.oid
            }
            fn encode(&self) -> Result<String, SQLError> {
                self.to_catalog_record()
            }
            fn read(
                registry: &mut $registry,
                name: &str,
                record: &str,
                source: &StorageReadControl,
                invoking: &CancellationToken,
            ) -> Result<NonZeroU32, SQLError> {
                registry.read_catalog_record(
                    name,
                    record,
                    source.memory(),
                    source.cancellation(),
                    invoking,
                )
            }
        }

        pub fn merge_private(
            catalog: Option<&dyn CatalogFacade>,
            current: &$registry,
            committed: &$registry,
        ) -> StorageBackendResult<$registry> {
            named_tuples::merge_private::<$row>(catalog, current, committed)
        }

        pub fn restore(
            catalog: &dyn CatalogFacade,
            memory: &MemoryBudget,
            cancellation: &CancellationToken,
        ) -> StorageBackendResult<$registry> {
            named_tuples::restore::<$row>(catalog, memory, cancellation)
        }
    };
}
pub(in crate::catalog) use stored_rows;
