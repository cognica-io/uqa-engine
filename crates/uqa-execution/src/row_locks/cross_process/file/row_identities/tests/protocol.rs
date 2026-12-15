//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Legacy shared-table versions cannot join a live exact-identity coordinator.

use super::super::super::{
    read_exact_at,
    relations::identities::REGISTRY_VERSION,
    row_claims::{
        table::{HEADER_VERSION, HEADER_VERSION_BYTES},
        tests::rejects_peer,
    },
    write_all_at, FileLockCoordinator,
};

#[test]
fn incompatible_live_claim_table_rejects_open_without_resetting_the_table() {
    let offset = u64::try_from(HEADER_VERSION_BYTES.start).unwrap();
    for legacy in 1..HEADER_VERSION {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("protocol.db");
        let coordinator = FileLockCoordinator::open(&path).unwrap();
        // The predecessor's process records and liveness bytes have the same layout.
        // Its live owner excludes a table reset even though entries have changed.
        write_all_at(&coordinator.claim_file, &legacy.to_be_bytes(), offset).unwrap();
        rejects_peer(&path, "invalid row claim table header");
        let mut version = [0; size_of::<u32>()];
        read_exact_at(&coordinator.claim_file, &mut version, offset).unwrap();
        assert_eq!(version, legacy.to_be_bytes());
        drop(coordinator);
        let reopened = FileLockCoordinator::open(&path).unwrap();
        read_exact_at(&reopened.claim_file, &mut version, offset).unwrap();
        assert_eq!(version, HEADER_VERSION.to_be_bytes());
    }
}

#[test]
fn incompatible_live_relation_registry_rejects_open_and_cold_epoch_rebuilds_it() {
    for legacy in 1..REGISTRY_VERSION {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("registry.db");
        let coordinator = FileLockCoordinator::open(&path).unwrap();
        let registry = rusqlite::Connection::open(&coordinator.relation_path).unwrap();
        registry
            .pragma_update(None, "user_version", legacy)
            .unwrap();
        rejects_peer(&path, "invalid relation registry version");
        assert_eq!(
            registry
                .pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
                .unwrap(),
            legacy
        );
        drop(registry);
        drop(coordinator);
        let reopened = FileLockCoordinator::open(&path).unwrap();
        assert_eq!(reopened.relation_registry_counts(), (0, 0));
        let registry = rusqlite::Connection::open(&reopened.relation_path).unwrap();
        assert_eq!(
            registry
                .pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
                .unwrap(),
            REGISTRY_VERSION
        );
    }
}
