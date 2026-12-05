//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::catalog::{
    roles::{RoleDefinition, RoleDefinitions},
    security::{
        authority::AuthorityCatalog,
        default_acl::{DefaultACLKey, DefaultACLRow, DefaultRights},
    },
};
use uqa_core::{memory::MemoryBudget, CancellationToken};

fn identity(oid: i64) -> RoleIdentity {
    RoleIdentity {
        oid,
        object_id: (oid as u128).to_le_bytes(),
    }
}

fn select() -> LargeObjectPrivileges {
    LargeObjectPrivileges {
        select: true,
        update: false,
    }
}

#[test]
fn current_image_preserves_metadata_across_directory_edits() {
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    let owner = identity(100);
    let reader = identity(101);
    let mut defaults = DefaultACLs::new();
    let mut objects = LargeObjects::new();
    objects.create_at(1, owner, &defaults).unwrap();
    objects.create_at(u32::MAX, owner, &defaults).unwrap();
    let initial = objects.clone();
    let captured = objects.capture(&control).unwrap();
    let duplicate = objects.create_at(1, reader, &defaults).unwrap_err();
    assert_eq!(duplicate.sqlstate(), Some("23505"));
    assert!(objects.shares_roots(&initial));

    let key = DefaultACLKey {
        owner,
        namespace: 0,
        object: DefaultACLObject::LargeObject,
    };
    let mut grants = key.baseline();
    grants.push(BoundACLEntry {
        role: Some(reader),
        grantor: owner,
        privileges: DefaultRights(2),
        grant_options: DefaultRights::default(),
    });
    defaults
        .insert(
            key,
            DefaultACLRow {
                oid: 19_000,
                temporary: false,
                acl: grants,
            },
        )
        .unwrap();
    objects.create_at(2, owner, &defaults).unwrap();
    let acl = objects.require_object(2).unwrap().acl.as_deref().unwrap();
    assert_eq!(acl.len(), 2);
    assert_eq!(acl[1].role, Some(reader));
    assert_eq!(acl[1].privileges, select());
    assert!(objects.require_object(1).unwrap().acl.is_none());
    objects.remove(&1).unwrap();
    assert_eq!(
        objects.require_object(1).unwrap_err().sqlstate(),
        Some("42704")
    );
    objects
        .insert(
            3,
            LargeObjectMetadata {
                owner,
                acl: Some(Vec::new()),
            },
        )
        .unwrap();
    assert!(objects.shares_definition(&u32::MAX, &initial));

    for (view, expected) in [
        (captured, initial),
        (objects.capture(&control).unwrap(), objects),
    ] {
        let mut bytes = Vec::new();
        view.write_image(&mut bytes, &token).unwrap();
        let restored = LargeObjects::read_image(&mut bytes.as_slice(), &memory, &token).unwrap();
        assert!(restored == expected);
    }
}

#[test]
fn large_object_authority_preserves_issued_grants_and_rejects_invalid_roles_and_options() {
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let (owner, grantee, recipient) = (identity(100), identity(101), identity(102));
    let roles = RoleDefinitions::try_from_iter([owner, grantee, recipient].map(|id| {
        let mut role = RoleDefinition::bootstrap();
        role.oid = id.oid;
        role.object_id = id.object_id;
        role.name = id.oid.to_string();
        (role.name.clone(), role)
    }))
    .unwrap();
    let authority = AuthorityCatalog::new(&roles, &memory, &token).unwrap();
    let grant = |role, grantor, options| BoundACLEntry {
        role,
        grantor,
        privileges: select(),
        grant_options: options,
    };
    let mut metadata = LargeObjectMetadata {
        owner,
        acl: Some(vec![
            grant(Some(grantee), owner, select()),
            grant(Some(recipient), grantee, LargeObjectPrivileges::default()),
        ]),
    };
    let check = |value: &LargeObjectMetadata| {
        crate::catalog::work::inline(authority.large_object_with_work(value, &mut ()))
    };
    check(&metadata).unwrap();
    metadata.acl.as_mut().unwrap()[0].grant_options = LargeObjectPrivileges::default();
    check(&metadata).unwrap();
    metadata.acl.as_mut().unwrap()[1].grantor.object_id = [7; 16];
    assert!(check(&metadata).is_err());
    metadata.acl = Some(vec![grant(None, owner, select())]);
    assert!(check(&metadata).is_err());
    metadata.acl = None;
    metadata.owner.object_id = [7; 16];
    assert!(check(&metadata).is_err());
}

#[test]
fn stored_metadata_rejects_invalid_rows_before_installing_the_oid() {
    let memory = MemoryBudget::new(1 << 16);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    let owner = identity(100);
    let metadata = LargeObjectMetadata {
        owner,
        acl: Some(vec![BoundACLEntry {
            role: None,
            grantor: owner,
            privileges: select(),
            grant_options: LargeObjectPrivileges::default(),
        }]),
    };
    let mut objects = LargeObjects::with_budget(&memory);
    let json = serde_json::to_string(&metadata).unwrap();
    let valid = serde_json::to_value(&metadata).unwrap();
    for (path, field) in [
        ("", "owner"),
        ("", "acl"),
        ("/acl/0", "grantor"),
        ("/acl/0", "grant_options"),
        ("/acl/0/privileges", "update"),
    ] {
        let mut row = valid.clone();
        row.pointer_mut(path)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove(field);
        assert!(
            objects.read_stored(1, &row.to_string(), &control).is_err(),
            "{path}/{field}"
        );
    }
    assert!(objects.read_stored(0, &json, &control).is_err());
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let stopped = ProductionControl::new(&memory, &token, &cancelled);
    assert!(objects.read_stored(1, &json, &stopped).is_err());
    let tiny = MemoryBudget::new(1);
    assert!(objects
        .read_stored(1, &json, &ProductionControl::new(&tiny, &token, &token))
        .is_err());
    assert_eq!(tiny.used(), 0);
    assert!(objects.is_empty());
    objects.read_stored(1, &json, &control).unwrap();
    assert_eq!(objects.require_object(1).unwrap(), &metadata);
    assert!(objects.read_stored(1, &json, &control).is_err());
    let mut bytes = Vec::new();
    objects
        .capture(&control)
        .unwrap()
        .write_image(&mut bytes, &token)
        .unwrap();
    let before = memory.used();
    for end in 0..bytes.len() {
        assert!(
            LargeObjects::read_image(&mut &bytes[..end], &memory, &token).is_err(),
            "{end}"
        );
    }
    assert_eq!(memory.used(), before);
}
