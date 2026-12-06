//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

fn member(xid: u32, status: MultiXactStatus) -> MultiXactMember {
    MultiXactMember {
        xid: NonZeroU32::new(xid).unwrap(),
        status,
    }
}

fn group(
    members: &[MultiXactMember],
    control: &StorageReadControl,
) -> VersionResult<MultiXactMembers> {
    let mut input = BudgetedVec::new(control.memory());
    input.extend_from_slice(members)?;
    MultiXactMembers::new(input, control)
}

#[test]
fn groups_retain_distinct_modes_for_one_xid_and_one_updating_member() {
    use MultiXactStatus::{ForKeyShare, ForNoKeyUpdate, ForShare, ForUpdate, NoKeyUpdate, Update};
    let control = StorageReadControl::with_limit(4096);
    for writer in [NoKeyUpdate, Update] {
        let input = [
            member(9, writer),
            member(u32::MAX, ForUpdate),
            member(9, ForNoKeyUpdate),
            member(4, ForShare),
            member(4, ForKeyShare),
        ];
        let group = group(&input, &control).unwrap();
        let expected = [input[4], input[3], input[2], input[0], input[1]];
        assert_eq!(group.members(), &expected);
        let bytes = group.encode(&control).unwrap();
        MultiXactMembers::validate(&bytes, &StorageReadControl::with_limit(0)).unwrap();
        assert_eq!(
            MultiXactMembers::decode(&bytes, &control)
                .unwrap()
                .members(),
            &expected
        );
    }
}

#[test]
fn malformed_members_fail_validation_and_materialization() {
    use MultiXactStatus::{ForKeyShare, NoKeyUpdate, Update};
    let control = StorageReadControl::with_limit(4096);
    assert!(group(&[], &control).is_err());
    assert!(group(&[member(1, ForKeyShare); 2], &control).is_err());
    assert!(group(&[member(1, Update), member(2, NoKeyUpdate)], &control).is_err());
    let malformed: &[&[u8]] = &[
        &[],
        &[1, 0, 0, 0],
        &[0, 0, 0, 0, 0],
        &[1, 0, 0, 0, 6],
        &[1, 0, 0, 0, 0, 1, 0, 0, 0, 0],
        &[2, 0, 0, 0, 0, 1, 0, 0, 0, 0],
        &[1, 0, 0, 0, 4, 2, 0, 0, 0, 5],
    ];
    for bytes in malformed {
        assert!(
            MultiXactMembers::validate(bytes, &control).is_err(),
            "{bytes:?}"
        );
        assert!(
            MultiXactMembers::decode(bytes, &control).is_err(),
            "{bytes:?}"
        );
    }
    let valid = [1, 0, 0, 0, 0];
    assert!(MultiXactMembers::decode(&valid, &StorageReadControl::with_limit(0)).is_err());
    control.cancellation().cancel();
    assert!(MultiXactMembers::validate(&valid, &control).is_err());
    assert!(MultiXactMembers::decode(&valid, &control).is_err());
}

#[test]
fn memory_group_images_pin_members_and_resume_allocation_after_restore() {
    use std::sync::Arc;

    let owner = uqa_core::memory::MemoryBudget::new(1 << 16);
    let source = MemoryMultiXactStore::new(&owner);
    let control = StorageReadControl::with_limit(1 << 16);
    let members = group(
        &[
            member(41, MultiXactStatus::ForKeyShare),
            member(42, MultiXactStatus::ForShare),
        ],
        &control,
    )
    .unwrap();
    let id = source.create_multi_xact(&members, &control).unwrap();
    let frozen = StorageReadControl::with_limit(1 << 16);
    let ((), cut) = source.capture_with(&frozen, || Ok(())).unwrap();
    let later = source.create_multi_xact(&members, &control).unwrap();
    let (captured, mut image) = cut.next_image(None, &control).unwrap().unwrap();
    assert_eq!(captured, id);
    assert!(cut.next_image(Some(id), &control).unwrap().is_none());
    let mut bytes = Vec::new();
    let mut part = [0; 3];
    loop {
        let n = image.read(&mut part).unwrap();
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&part[..n]);
    }
    let restored = Arc::new(MemoryMultiXactStore::new(&owner));
    let decode = |id, bytes: &[u8]| {
        restored
            .image_input(id, &control)
            .unwrap()
            .read(&mut &*bytes)
    };
    assert!(decode(id, &bytes[..bytes.len() - 1]).is_err());
    assert!(restored.multi_xact_members(id, &control).unwrap().is_none());
    decode(id, &bytes).unwrap();
    assert!(decode(id, &bytes).is_err());
    assert_eq!(
        restored
            .multi_xact_members(id, &control)
            .unwrap()
            .unwrap()
            .members(),
        members.members()
    );
    assert_eq!(
        restored.create_multi_xact(&members, &control).unwrap(),
        later
    );
    let (_, mut reader) = cut.next_image(None, &control).unwrap().unwrap();
    drop((cut, source));
    assert!(frozen.memory().used() > 0);
    frozen.cancellation().cancel();
    assert!(reader.read(&mut part).is_err());
    assert_eq!(frozen.memory().used(), 0);
}
