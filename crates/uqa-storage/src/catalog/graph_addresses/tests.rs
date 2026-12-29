//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::key_value::{KeyValueCatalog, MemoryKeyValueStore};
use std::num::NonZeroU64;
use std::sync::Arc;

fn catalog() -> KeyValueCatalog {
    KeyValueCatalog::new(Arc::new(MemoryKeyValueStore::new()))
}

#[test]
fn point_and_page_reads_reject_nonincreasing_displacements() -> StorageBackendResult<()> {
    let catalog = catalog();
    let addresses = GraphAddresses::new(&catalog, "item::catalog", GraphEntityKind::Vertex);
    let (logical, physical) = (11, 29);
    addresses.insert(logical, physical)?;
    assert_eq!(addresses.physical(logical)?, Some(physical));
    assert_eq!(addresses.maximum_displacement()?, physical - logical);
    let key = addresses.key(Logical(Record::Displacement), logical);
    for invalid in [logical, logical - 1] {
        catalog.set_metadata(&key, &invalid.to_string())?;
        assert!(addresses.maximum_displacement().is_err());
        assert!(addresses.physical(logical).is_err());
    }
    Ok(())
}

#[test]
fn inverse_addresses_must_point_to_a_lower_id() -> StorageBackendResult<()> {
    let catalog = catalog();
    let addresses = GraphAddresses::new(&catalog, "item::catalog", GraphEntityKind::Edge);
    let (logical, physical) = (11, 29);
    addresses.insert(logical, physical)?;
    assert_eq!(addresses.logical(physical)?, logical);
    let key = addresses.key(Physical, physical);
    for invalid in [physical, physical + 1] {
        catalog.set_metadata(&key, &invalid.to_string())?;
        assert!(addresses.logical(physical).is_err());
    }
    Ok(())
}

#[test]
fn point_and_page_reads_distinguish_absent_versions_from_zero() -> StorageBackendResult<()> {
    let catalog = catalog();
    let addresses = GraphAddresses::new(&catalog, "item::catalog", GraphEntityKind::Vertex);
    let logical = 11;
    addresses.set_version(logical, NonZeroU64::new(3))?;
    assert_eq!(addresses.version(logical)?, Some(3));
    assert_eq!(addresses.last_version()?, 3);
    addresses.set_version(logical, None)?;
    assert_eq!(addresses.version(logical)?, None);
    assert_eq!(addresses.last_version()?, 0);
    catalog.set_metadata(&addresses.key(Logical(Record::Version), logical), "0")?;
    assert!(addresses.last_version().is_err());
    assert!(addresses.version(logical).is_err());
    Ok(())
}
