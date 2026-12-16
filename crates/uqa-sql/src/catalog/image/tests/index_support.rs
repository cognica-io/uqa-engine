//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Each index support record must survive capture and restore at any byte boundary.

use super::{
    byte_windows::{assert_retirement, read_windowed, WINDOWS},
    streamed, CancellationToken, IndexSupport, MemoryBudget, ProductionControl, RoleIdentity,
};
use crate::catalog::{
    access_methods::BTREE,
    index::operator_families::declared::{
        Class, Member, MemberSlot, MemberTarget, NamedSupport, StoredIndexSupport, StoredName,
        SupportObject,
    },
};
use std::{mem::size_of, num::NonZeroU32};

fn id(raw: u32) -> NonZeroU32 {
    NonZeroU32::new(raw).unwrap()
}

fn entries() -> [StoredIndexSupport; 4] {
    let declaration = NamedSupport {
        namespace: id(48),
        name: StoredName::new("가격.순서").unwrap(),
        owner: RoleIdentity::BOOTSTRAP,
    };
    let family = id(32001);
    let class = id(32002);
    let slot = MemberSlot {
        family,
        left: id(91),
        right: id(91),
        number: 1,
    };
    let row = |oid, object| StoredIndexSupport {
        oid,
        method: BTREE.oid,
        object,
        temporary: false,
    };
    [
        row(family, SupportObject::Family(declaration)),
        row(
            class,
            SupportObject::Class(Class {
                declaration,
                family,
                input: slot.left,
                key: None,
                is_default: true,
            }),
        ),
        row(
            id(32003),
            SupportObject::Member(Member {
                slot,
                target: MemberTarget::Operator {
                    operator: id(52),
                    sort_family: None,
                },
                class: Some(class),
            }),
        ),
        row(
            id(32004),
            SupportObject::Member(Member {
                slot,
                target: MemberTarget::Function(id(73)),
                class: Some(class),
            }),
        ),
    ]
}

fn encode(values: &IndexSupport) -> Vec<u8> {
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let captured = values
        .capture(&ProductionControl::new(&memory, &token, &token))
        .unwrap();
    let bytes = streamed(captured.image_reader(&token).unwrap(), 1);
    assert_eq!(
        streamed(captured.image_reader(&token).unwrap(), 4096),
        bytes
    );
    bytes
}

#[test]
fn index_support_retires_each_window_and_preserves_member_identities() {
    let rows = entries();
    let source = IndexSupport::try_from_iter(rows.map(|row| (row.oid.get(), row))).unwrap();
    let bytes = encode(&source);
    let token = CancellationToken::new();
    for (width, steps) in WINDOWS {
        let memory = MemoryBudget::new(1 << 20);
        let restored = read_windowed(
            IndexSupport::image_input(&memory, &memory, &token).unwrap(),
            &bytes,
            width,
            steps,
        );
        for row in rows {
            assert_eq!(restored.get(&row.oid.get()), Some(&row));
        }
        assert_eq!(encode(&restored), bytes);
        drop(restored);
        assert_eq!(memory.used(), 0);
    }
    assert_retirement(&bytes, IndexSupport::image_input);
}

#[test]
fn index_support_rejects_invalid_identity_and_unused_record_fields() {
    let rows = entries();
    for (index, field, changed) in [
        (0, 0, 0),
        (0, 1, u32::MAX),
        (0, 2, 0),
        (0, 4, 0),
        (0, 5, 0),
        (0, StoredIndexSupport::WIDTH - 1, 1),
        (1, 3, 0),
        (1, 6, 2),
        (1, 7, 0),
        (1, 9, 1),
        (2, 4, 0),
        (2, 5, 0),
        (2, 6, 0),
        (2, 6, u32::MAX),
        (2, 7, 0),
        (3, 8, 1),
        (3, StoredIndexSupport::WIDTH - 1, 1),
    ] {
        let mut fields = rows[index].fields(rows[index].oid.get());
        fields[field] = changed;
        assert!(
            StoredIndexSupport::from_fields(fields).is_none(),
            "{index}/{field}"
        );
    }
    let mut broken = rows[0];
    let (_, named) = broken.object.declaration_mut().unwrap();
    named.owner.object_id.fill(0);
    assert!(StoredIndexSupport::from_fields(broken.fields(broken.oid.get())).is_none());
    let source = IndexSupport::try_from_iter(rows.map(|row| (row.oid.get(), row))).unwrap();
    let mut bytes = encode(&source);
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let mut chunks = bytes.rchunks_exact_mut(size_of::<[u32; StoredIndexSupport::WIDTH]>());
    let last = chunks.next().unwrap();
    last.copy_from_slice(chunks.next().unwrap());
    assert!(IndexSupport::read_image(&mut bytes.as_slice(), &memory, &token).is_err());
    assert_eq!(memory.used(), 0);
}
