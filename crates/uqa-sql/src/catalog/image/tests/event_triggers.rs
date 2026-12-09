//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::byte_windows::{assert_retirement, read_windowed};
use crate::{
    ast::{CommandTag, EventEnableMode},
    catalog::events::{DatabaseEvent, EventTriggerSelection, EventTriggers, StoredEventTrigger},
};
use std::num::NonZeroU32;
use uqa_core::{
    catalog_role::RoleIdentity,
    memory::{MemoryBudget, ProductionControl},
    CancellationToken,
};

#[test]
fn event_trigger_records_and_windowed_images_retain_identity_and_ordered_filters() {
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    let mut original = EventTriggers::with_budget(&memory);
    let mut disk = EventTriggers::with_budget(&memory);
    let modes = [
        (
            "접속",
            40,
            DatabaseEvent::Login,
            EventEnableMode::Disabled,
            None,
        ),
        (
            "end",
            41,
            DatabaseEvent::DDLCommandEnd,
            EventEnableMode::Replica,
            Some(vec![
                CommandTag::DropTable,
                CommandTag::CreateTable,
                CommandTag::DropTable,
            ]),
        ),
        (
            "rewrite",
            42,
            DatabaseEvent::TableRewrite,
            EventEnableMode::Always,
            Some(vec![CommandTag::AlterTable]),
        ),
    ];
    for (name, oid, event, enabled, tags) in modes {
        let row = StoredEventTrigger {
            oid: NonZeroU32::new(oid).unwrap(),
            owner: RoleIdentity::BOOTSTRAP,
            function_oid: NonZeroU32::new(100).unwrap(),
            enabled,
            selection: EventTriggerSelection { event, tags },
        };
        let text = row.to_catalog_record().unwrap();
        assert_eq!(
            disk.read_catalog_record(name, &text, &control).unwrap(),
            row.oid
        );
        assert!(disk.read_catalog_record(name, &text, &control).is_err());
        original.insert(name.into(), row).unwrap();
    }
    assert_eq!(disk, original);
    let mut bytes = Vec::new();
    original
        .capture(&control)
        .unwrap()
        .write_image(&mut bytes, &token)
        .unwrap();
    let input = EventTriggers::image_input(&memory, &memory, &token).unwrap();
    assert_eq!(read_windowed(input, &bytes, 1, 1), original);
    assert_retirement(&bytes, EventTriggers::image_input);
}

#[test]
fn event_trigger_records_reject_invalid_identities_filters_and_trailing_fields() {
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    let origin = serde_json::json!([
        16_405,
        RoleIdentity::BOOTSTRAP,
        16_404,
        "O",
        "table_rewrite",
        ["ALTER TABLE"]
    ]);
    let mut rows = EventTriggers::with_budget(&memory);
    for (index, invalid) in [
        (0, serde_json::json!(0)),
        (2, serde_json::json!(0)),
        (3, serde_json::json!("?")),
        (4, serde_json::json!("login")),
        (5, serde_json::json!(["CREATE TABLE"])),
        (5, serde_json::json!(["alter table"])),
        (5, serde_json::json!([])),
    ] {
        let mut value = origin.clone();
        value[index] = invalid;
        assert!(rows
            .read_catalog_record("watch", &value.to_string(), &control)
            .is_err());
        assert!(rows.is_empty());
    }
    for name in [
        "",
        "bad\0name",
        &"a".repeat(crate::catalog::name::STORAGE_BYTES),
    ] {
        assert!(rows
            .read_catalog_record(name, &origin.to_string(), &control)
            .is_err());
    }
    let mut extra = origin;
    extra.as_array_mut().unwrap().push(serde_json::Value::Null);
    assert!(rows
        .read_catalog_record("watch", &extra.to_string(), &control)
        .is_err());
    assert!(rows.is_empty());
}
