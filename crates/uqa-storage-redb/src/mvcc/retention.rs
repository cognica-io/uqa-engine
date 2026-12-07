//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Every record adapter over one exclusively owned redb database shares snapshot admission.

use redb::Database;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use uqa_storage::mvcc::{DatabaseId, MetadataEpoch, SnapshotRegistry, VersionError, VersionResult};

type Registries<T> = HashMap<usize, (DatabaseId, Weak<T>)>;

pub(super) fn registry(
    database: &Arc<Database>,
    identity: DatabaseId,
) -> VersionResult<Arc<SnapshotRegistry>> {
    static REGISTRIES: OnceLock<Mutex<Registries<SnapshotRegistry>>> = OnceLock::new();
    shared_registry(&REGISTRIES, database, identity)
}

pub(super) fn metadata_registry(
    database: &Arc<Database>,
    identity: DatabaseId,
) -> VersionResult<Arc<SnapshotRegistry<MetadataEpoch>>> {
    static REGISTRIES: OnceLock<Mutex<Registries<SnapshotRegistry<MetadataEpoch>>>> =
        OnceLock::new();
    shared_registry(&REGISTRIES, database, identity)
}

pub(super) fn tuple_publication(
    database: &Arc<Database>,
    identity: DatabaseId,
) -> VersionResult<Arc<super::tuple_publication::Publication>> {
    static REGISTRIES: OnceLock<Mutex<Registries<super::tuple_publication::Publication>>> =
        OnceLock::new();
    shared_registry(&REGISTRIES, database, identity)
}

fn shared_registry<T: Default>(
    cache: &OnceLock<Mutex<Registries<T>>>,
    database: &Arc<Database>,
    identity: DatabaseId,
) -> VersionResult<Arc<T>> {
    let key = Arc::as_ptr(database) as usize;
    let mut registries = cache
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    registries.retain(|_, (_, registry)| registry.strong_count() != 0);
    if let Some((old_identity, registry)) = registries.get(&key) {
        if let Some(registry) = registry.upgrade() {
            if *old_identity != identity {
                return Err(VersionError::WrongDatabase);
            }
            return Ok(registry);
        }
    }
    let registry = Arc::new(T::default());
    registries.insert(key, (identity, Arc::downgrade(&registry)));
    Ok(registry)
}
