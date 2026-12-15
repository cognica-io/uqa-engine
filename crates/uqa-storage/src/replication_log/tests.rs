//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

fn number(n: u16) -> ReplicationOriginNumber {
    ReplicationOriginNumber::try_from(n).unwrap()
}

#[test]
fn completion_uses_the_record_end_and_never_moves_remote_progress_backwards() {
    let id = number(1);
    let mut image = ReplicationImage::default();
    let mut end = 0;
    for remote in [9, 14, 11] {
        let change = if end == 0 {
            Change::Set(LogSequenceNumber(remote))
        } else {
            Change::Finish {
                xid: 1,
                stamp: Stamp {
                    remote: LogSequenceNumber(remote),
                    timestamp: 7,
                },
            }
        };
        let bytes = serde_json::to_vec(&Record { origin: id, change }).unwrap();
        image = image.read(1).unwrap().append(id, change, 1).unwrap();
        end += bytes.len() as u64;
        let log = image.read(1).unwrap();
        assert_eq!(log.end, end);
        let pos = log.position(id).unwrap();
        if matches!(change, Change::Finish { .. }) {
            assert_eq!(pos.local, LogSequenceNumber(end));
            assert_eq!(pos.remote, LogSequenceNumber(14));
        } else {
            assert_eq!(pos.local, LogSequenceNumber(0));
            assert_eq!(pos.remote, LogSequenceNumber(remote));
        }
    }
    let moved = image
        .read(1)
        .unwrap()
        .append(id, Change::Set(LogSequenceNumber(2)), 1)
        .unwrap();
    let pos = moved.read(1).unwrap().position(id).unwrap();
    assert_eq!(pos.remote, LogSequenceNumber(2));
    assert_eq!(pos.local, LogSequenceNumber(end));
}

#[test]
fn clearing_and_reusing_a_slot_preserves_other_positions_and_old_images() {
    let mut image = ReplicationImage::default();
    for n in 1..=2 {
        image = image
            .read(2)
            .unwrap()
            .append(number(n), Change::Set(LogSequenceNumber(u64::from(n))), 2)
            .unwrap();
    }
    let old = image.clone();
    let log = image.read(2).unwrap();
    assert!(log
        .append(number(3), Change::Set(LogSequenceNumber(0)), 2)
        .is_err());
    image = image
        .read(2)
        .unwrap()
        .append(number(1), Change::Drop, 2)
        .unwrap();
    assert!(image.read(2).unwrap().position(number(1)).is_none());
    image = image
        .read(2)
        .unwrap()
        .append(number(3), Change::Set(LogSequenceNumber(0)), 2)
        .unwrap();
    let slots = |image: &ReplicationImage| {
        image
            .read(2)
            .unwrap()
            .into_positions()
            .map(|p| (p.origin.get(), p.remote.0))
            .collect::<Vec<_>>()
    };
    assert_eq!(slots(&old), vec![(1, 1), (2, 2)]);
    assert_eq!(slots(&image), vec![(3, 0), (2, 2)]);
}

#[test]
fn damaged_checkpoints_and_unsupported_record_identities_are_rejected() {
    let log = ReplicationLog::default();
    let first = log
        .append(number(1), Change::Set(LogSequenceNumber(4)), 2)
        .unwrap();
    let image = first
        .read(2)
        .unwrap()
        .append(number(2), Change::Set(LogSequenceNumber(5)), 2)
        .unwrap();
    let valid: serde_json::Value = serde_json::from_slice(image.as_ref()).unwrap();
    let reject = |data: serde_json::Value| {
        assert!(
            ReplicationLog::recover(&data.to_string(), 2).is_err(),
            "{data}"
        );
    };
    for reserved in [0, u16::MAX] {
        let mut record = valid.clone();
        record["record"]["origin"] = reserved.into();
        reject(record);
        let mut checkpoint = valid.clone();
        checkpoint["checkpoint"]["slots"][0]["origin"] = reserved.into();
        reject(checkpoint);
    }
    let mut duplicate = valid.clone();
    duplicate["checkpoint"]["slots"]
        .as_array_mut()
        .unwrap()
        .push(valid["checkpoint"]["slots"][0].clone());
    reject(duplicate);
    let mut future = valid.clone();
    future["checkpoint"]["slots"][0]["local"] = u64::MAX.into();
    reject(future);
    let mut oversized = valid.clone();
    oversized["checkpoint"]["slots"] = serde_json::json!([null, null, null]);
    let error = ReplicationLog::recover(&oversized.to_string(), 2).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("at most 2 replication origin slots"),
        "{error}"
    );
    let mut exhausted = valid;
    exhausted["checkpoint"]["end"] = u64::MAX.into();
    reject(exhausted);
    assert!(ReplicationLog::recover("{}", 2).is_err());
    assert!(ReplicationLog::default()
        .append(number(1), Change::Drop, 2)
        .is_err());
}

#[test]
fn reservations_are_log_positions_and_survive_origin_replay_and_slot_reuse() {
    use super::slots::{OutputPlugin, SlotChange, Source};
    use uqa_core::replication_slot::SlotName;

    let name = SlotName::parse("orders").unwrap();
    let create = || SlotChange::Create {
        name,
        source: Source::Logical {
            plugin: OutputPlugin::PGOutput,
            catalog_xmin: std::num::NonZeroU32::new(55).unwrap(),
            two_phase: true,
            failover: true,
        },
        now: 7,
    };
    let initial = ReplicationLog::default().change_slot(create(), 2).unwrap();
    let opened = initial.read(2).unwrap();
    let start = opened.position_at_end();
    let first = opened.output_slots().next().unwrap();
    assert_eq!(first.creation, start);
    assert_eq!(first.progress(), Some(start));
    assert_eq!(first.logical.unwrap().two_phase_at, Some(start));
    assert!(initial.read(2).unwrap().change_slot(create(), 2).is_err());
    assert!(initial
        .read(2)
        .unwrap()
        .change_slot(
            SlotChange::Advance {
                name,
                position: LogSequenceNumber(start.0 + 1),
                now: 8,
            },
            2
        )
        .is_err());
    let id = number(1);
    let advanced = opened
        .append(id, Change::Set(LogSequenceNumber(33)), 2)
        .unwrap();
    let log = advanced.read(2).unwrap();
    let next = log.position_at_end();
    assert!(next > start);
    let image = log
        .change_slot(
            SlotChange::Advance {
                name,
                position: next,
                now: 9,
            },
            2,
        )
        .unwrap();
    let log = image.read(2).unwrap();
    assert_eq!(log.position(id).unwrap().remote, LogSequenceNumber(33));
    let slot = log.output_slots().next().unwrap();
    assert_eq!(slot.progress(), Some(next));
    assert_eq!(slot.restart, Some(start));
    assert!(image
        .read(2)
        .unwrap()
        .change_slot(
            SlotChange::Advance {
                name,
                position: start,
                now: 10
            },
            2
        )
        .is_err());
    let dropped = log.change_slot(SlotChange::Drop(name), 2).unwrap();
    let log = dropped.read(2).unwrap();
    assert_eq!(log.output_slots().count(), 0);
    let new = log.change_slot(create(), 2).unwrap().read(2).unwrap();
    assert!(new.output_slots().next().unwrap().creation > next);
    assert_eq!(initial.read(2).unwrap().output_slots().next(), Some(first));

    let valid: serde_json::Value = serde_json::from_slice(advanced.as_ref()).unwrap();
    for (field, invalid) in [
        ("name", serde_json::json!("Bad")),
        ("creation", serde_json::json!(0)),
        ("restart", serde_json::json!(u64::MAX)),
    ] {
        let mut data = valid.clone();
        data["checkpoint"]["output"][0][field] = invalid;
        assert!(ReplicationLog::recover(&data.to_string(), 2).is_err());
    }
}

#[test]
fn temporary_reservations_do_not_enter_the_recovered_slot_pool() {
    let log = ReplicationLog::default()
        .change_slot(slots::SlotChange::Reserve, 1)
        .unwrap()
        .read(1)
        .unwrap();
    assert!(log.position_at_end().0 > 0);
    assert!(log.output_slots().next().is_none());
    assert!(log.positions().next().is_none());
}
