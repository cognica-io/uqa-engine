//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{build_pg_authid, build_pg_group, build_pg_roles};
use crate::catalog::{test_support::empty_catalog, CatalogReadView};
use uqa_core::{ArrayValue, Value};
use uqa_sql::catalog::roles::{
    identity::{RoleBinding, RoleIdentity},
    RoleDefinitions, RoleMembership, RoleMembershipKey, RoleMemberships,
};
use uqa_sql::{ast::RoleAttribute, catalog::roles::RoleDefinition};

#[test]
fn private_and_public_role_projections_share_one_snapshot_and_keep_password_masking_separate() {
    let mut role = RoleDefinition::bootstrap();
    role.oid = 20_000;
    role.object_id = [1; 16];
    role.name = "reader".into();
    role.connection_limit = 7;
    role.attributes = [RoleAttribute::Login, RoleAttribute::Replication].into();
    let mut snapshot = empty_catalog().snapshot().clone();
    snapshot.definitions.roles = uqa_core::memory::RetainedValue::new(
        RoleDefinitions::try_from_iter([(role.name.clone(), role.clone())]).unwrap(),
    );
    let original = CatalogReadView::new(snapshot.clone());
    role.name = "renamed".into();
    role.connection_limit = 9;
    snapshot.definitions.roles = uqa_core::memory::RetainedValue::new(
        RoleDefinitions::try_from_iter([(role.name.clone(), role)]).unwrap(),
    );
    let updated = CatalogReadView::new(snapshot);

    for (catalog, expected_name, expected_limit) in
        [(&original, "reader", 7), (&updated, "renamed", 9)]
    {
        let private = build_pg_authid(catalog).remove(0);
        assert_eq!(private.len(), 12);
        assert_eq!(private["oid"], Value::Int(20_000));
        assert_eq!(private["rolname"], Value::Str(expected_name.into()));
        assert_eq!(private["rolconnlimit"], Value::Int(expected_limit));
        assert_eq!(private["rolpassword"], Value::Null);
        assert_eq!(private["rolvaliduntil"], Value::Null);
        for attribute in [
            "rolsuper",
            "rolinherit",
            "rolcreaterole",
            "rolcreatedb",
            "rolbypassrls",
        ] {
            assert_eq!(private[attribute], Value::Bool(false), "{attribute}");
        }
        for attribute in ["rolcanlogin", "rolreplication"] {
            assert_eq!(private[attribute], Value::Bool(true), "{attribute}");
        }
        let mut public = build_pg_roles(catalog).unwrap().remove(0);
        assert_eq!(
            public.remove("rolpassword"),
            Some(Value::Str("********".into()))
        );
        assert_eq!(public.remove("rolconfig"), Some(Value::Null));
        public.insert("rolpassword".into(), Value::Null);
        assert_eq!(public, private);
    }
}

#[test]
fn pg_group_projects_non_login_roles_and_member_oid_lists() {
    let bootstrap = RoleDefinition::bootstrap();
    let mut group_with_member = RoleDefinition::bootstrap();
    group_with_member.oid = 20_010;
    group_with_member.object_id = [2; 16];
    group_with_member.name = "analysts".into();
    group_with_member.attributes.clear();

    let mut empty_group = RoleDefinition::bootstrap();
    empty_group.oid = 20_011;
    empty_group.object_id = [3; 16];
    empty_group.name = "empty_group".into();
    empty_group.attributes.clear();

    let mut member = RoleDefinition::bootstrap();
    member.oid = 20_012;
    member.object_id = [4; 16];
    member.name = "alice".into();
    member.attributes = [RoleAttribute::Login].into();

    let mut snapshot = empty_catalog().snapshot().clone();
    snapshot.definitions.roles = uqa_core::memory::RetainedValue::new(
        RoleDefinitions::try_from_iter([
            (bootstrap.name.clone(), bootstrap.clone()),
            (group_with_member.name.clone(), group_with_member.clone()),
            (empty_group.name.clone(), empty_group.clone()),
            (member.name.clone(), member.clone()),
        ])
        .unwrap(),
    );
    let key = RoleMembershipKey {
        role: RoleIdentity {
            oid: group_with_member.oid,
            object_id: group_with_member.object_id,
        },
        member: RoleIdentity {
            oid: member.oid,
            object_id: member.object_id,
        },
        grantor: RoleIdentity::BOOTSTRAP,
    };
    let membership = RoleMembership {
        oid: 20_020,
        role: RoleBinding::new(
            group_with_member.name.clone(),
            u32::try_from(group_with_member.oid).unwrap(),
            group_with_member.object_id,
        ),
        member: RoleBinding::new(
            member.name.clone(),
            u32::try_from(member.oid).unwrap(),
            member.object_id,
        ),
        grantor: RoleBinding::new(bootstrap.name, 10, bootstrap.object_id),
        admin_option: false,
        inherit_option: true,
        set_option: true,
    };
    snapshot.definitions.role_memberships = uqa_core::memory::RetainedValue::new(
        RoleMemberships::try_from_iter([(key, membership)]).unwrap(),
    );

    let catalog = CatalogReadView::new(snapshot);
    let groups = build_pg_group(&catalog).unwrap();
    assert_eq!(groups.len(), 2);
    let analysts = groups
        .iter()
        .find(|row| row["groname"] == Value::Str("analysts".into()))
        .unwrap();
    assert_eq!(analysts["grosysid"], Value::Int(20_010));
    assert_eq!(
        analysts["grolist"],
        Value::Array(ArrayValue::try_new(vec![Value::Int(20_012)]).unwrap())
    );
    let empty = groups
        .iter()
        .find(|row| row["groname"] == Value::Str("empty_group".into()))
        .unwrap();
    assert_eq!(empty["grosysid"], Value::Int(20_011));
    assert_eq!(
        empty["grolist"],
        Value::Array(ArrayValue::try_new(Vec::new()).unwrap())
    );
}
