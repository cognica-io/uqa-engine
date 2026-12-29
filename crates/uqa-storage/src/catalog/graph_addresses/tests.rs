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
    assert_eq!(addresses.displacements(None, 1)?, [(logical, physical)]);
    let key = addresses.key(Logical(Record::Displacement), logical);
    for invalid in [logical, logical - 1] {
        catalog.set_metadata(&key, &invalid.to_string())?;
        assert!(addresses.displacements(None, 1).is_err());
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

#[test]
fn page_stops_before_invalid_data_and_seeks_past_previous_keys() -> StorageBackendResult<()> {
    let source = catalog();
    let addresses = GraphAddresses::new(&source, "ordered::graph", GraphEntityKind::Vertex);
    let key = |id| addresses.key(Logical(Record::Displacement), id);
    addresses.insert(9, 21)?;
    addresses.insert(1, 32)?;
    source.set_metadata(&key(4), "4")?;
    assert_eq!(addresses.displacements(None, 1)?, [(1, 32)]);
    assert!(addresses.displacements(Some(1), 1).is_err());
    assert_eq!(addresses.displacements(Some(4), 1)?, [(9, 21)]);
    source.delete_metadata(&key(4))?;
    assert_eq!(addresses.displacements(Some(4), 1)?, [(9, 21)]);
    Ok(())
}

#[test]
fn transfer_seeks_past_removed_keys_in_both_address_families() -> StorageBackendResult<()> {
    let source = catalog();
    let dest = catalog();
    let kind = GraphEntityKind::Edge;
    let start = GraphAddresses::new(&source, "a::b", kind);
    let last = u64::try_from(MAX_GRAPH_ID_PAGE).unwrap() + 1;
    for id in (1..=last).rev() {
        start.insert(id, 2 * last - id + 1)?;
        start.set_version(id, NonZeroU64::new(id))?;
    }
    start.copy_to(&dest)?;
    start.remove_or_rename(Some("b::a"))?;
    assert!(start.displacements(None, 1)?.is_empty());
    assert_eq!(start.last_version()?, 0);
    for new in [
        GraphAddresses::new(&dest, "a::b", kind),
        GraphAddresses::new(&source, "b::a", kind),
    ] {
        assert_eq!(new.last_version()?, last);
        assert_eq!(new.displacements(Some(last - 1), 1)?, [(last, last + 1)]);
        for id in 1..=last {
            let physical = 2 * last - id + 1;
            assert_eq!(start.logical(physical)?, physical);
            assert_eq!(new.logical(physical)?, id);
            assert_eq!(new.physical(id)?, Some(physical));
            assert_eq!(new.version(id)?, Some(id));
        }
        new.remove_or_rename(None)?;
        assert!(new.displacements(None, 1)?.is_empty());
        assert_eq!(new.last_version()?, 0);
    }
    Ok(())
}
