//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    initial_random_state, Analyzer, Arc, BTreeMap, CatalogFacade, DeepModel, DurableCatalogState,
    Engine, EpochCoordinator, FieldName, ManagedConnection, Path, PersistentStorageBackend,
    PersistentStorageProvider, PersistentStorageSession, QueryRuntime, RuntimeExtensions,
    SQLiteCompressedContainerAnchor, SQLiteCompressionOptions, SQLiteError, SQLiteStorageProvider,
    SessionContext, StorageBackendError, StorageBackendResult, StorageContext, TableSchema,
    TableState, VectorIndex, SQL_FUNCTION_DEPTH_LIMIT,
};

// Synchronous restore and transaction refresh visit the same fixed-width catalogs in input order.
macro_rules! type_support_catalogs {
    ($visit:ident) => {
        $visit!(transforms);
        $visit!(casts);
        $visit!(operators);
        $visit!(index_support);
    };
}

mod authenticated_session;
pub use authenticated_session::{ClientLogin, ClientLoginError, ClientSessionSource};
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod authority_input;
#[cfg(test)]
thread_local! {
    pub(crate) static PINNED_REVISION_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
mod cache_refresh;
mod catalog_reload;
mod catalog_sync;
mod data_sync;
mod graphs;
mod key_identities;
mod lifecycle;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod persistent_input;
mod registries;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod routine_input;
mod session_seed;
mod startup;
pub use startup::DatabaseStartup;
mod statistics;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod table_input;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod type_input;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(crate) use persistent_input::{PersistentEngineInput, PersistentEngineState};
mod table_restore;
mod tuple_locations;
pub(crate) use tuple_locations::{CatalogTupleLocations, TupleCreators};
mod value_restoration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CatalogRestoreMode {
    InitialMigration,
    LoadOnly,
}

impl CatalogRestoreMode {
    pub(crate) fn allows_migration(self) -> bool {
        self == Self::InitialMigration
    }
}

#[cfg(test)]
mod tests;
