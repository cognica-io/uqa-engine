//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::catalog::named_tuples::write;
use crate::catalog::named_tuples::Family;
use std::num::NonZeroU32;
use std::sync::Arc;
use uqa_core::catalog_role::RoleIdentity;
use uqa_sql::{
    ast::EventEnableMode,
    catalog::events::{DatabaseEvent, EventTriggerSelection},
};
use uqa_storage::PersistentStorageSession;
use uqa_storage::{catalog::input::CatalogInputLimits, read_control::StorageReadControl};
use uqa_storage_sqlite::SQLiteKeyValueStorage;

fn restore_in_windows(
    catalog: Arc<dyn CatalogFacade>,
    control: &StorageReadControl,
) -> StorageBackendResult<EventTriggers> {
    let limit = control.memory().limit();
    let mut input = EventTriggerCatalogInput::new(
        catalog,
        CatalogInputLimits {
            maximum_key_bytes: limit,
            maximum_value_bytes: limit,
        },
        control.memory(),
        control,
    )?;
    loop {
        if let Some(rows) = input.advance(1)? {
            return Ok(rows);
        }
    }
}

#[test]
fn restoring_event_triggers_checks_names_heads_and_physical_rows_together() {
    let store = SQLiteKeyValueStorage::open_in_memory().unwrap();
    let session =
        PersistentStorageSession::new(Arc::new(store.catalog()), Arc::new(store.backend()));
    let trigger = StoredEventTrigger {
        oid: NonZeroU32::new(28_001).unwrap(),
        owner: RoleIdentity::BOOTSTRAP,
        function_oid: NonZeroU32::new(28_000).unwrap(),
        enabled: EventEnableMode::default(),
        selection: EventTriggerSelection {
            event: DatabaseEvent::DDLCommandEnd,
            tags: None,
        },
    };
    let name = "quoted \"한글\"";
    session.backend.begin_transaction().unwrap();
    write(&session, None, Some((name, &trigger))).unwrap();
    session.backend.commit_transaction().unwrap();
    let memory = MemoryBudget::new(1 << 20);
    let cancellation = CancellationToken::new();
    let control = StorageReadControl::new(&memory, &cancellation);
    let verify = |valid| {
        for rows in [
            restore(session.catalog.as_ref(), &memory, &cancellation),
            restore_in_windows(session.catalog.clone(), &control),
        ] {
            if valid {
                assert_eq!(rows.unwrap().get(name), Some(&trigger));
            } else {
                let err = rows.expect_err("incomplete physical catalog was accepted");
                assert_eq!(
                    crate::storage_errors::storage_error("restore", &err).sqlstate(),
                    Some("XX001"),
                    "{err}"
                );
            }
        }
        assert_eq!(memory.used(), 0);
    };
    verify(true);
    for family in Family::ALL {
        let records = session
            .catalog
            .metadata_with_prefix(&family.prefix::<StoredEventTrigger>())
            .unwrap();
        let [(key, value)] = records.as_slice() else {
            panic!("expected exactly one stored record")
        };
        session.catalog.delete_metadata(key).unwrap();
        verify(false);
        session.catalog.set_metadata(key, value).unwrap();
    }
    let key = key(name);
    let link = session.catalog.get_metadata(&key).unwrap().unwrap();
    let wrong_name = super::key("different");
    session.catalog.delete_metadata(&key).unwrap();
    session.catalog.set_metadata(&wrong_name, &link).unwrap();
    verify(false);
    session.catalog.delete_metadata(&wrong_name).unwrap();
    session.catalog.set_metadata(&key, &link).unwrap();
    verify(true);
}
