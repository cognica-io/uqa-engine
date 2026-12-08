//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_sql::catalog::roles::RoleDefinitions;
use uqa_sql::{ast::RoleAttribute, catalog::roles::RoleDefinition};

pub(super) fn binding(name: &str, types: &[&str]) -> FunctionBinding {
    let arguments: Vec<String> = types.iter().map(|ty| (*ty).into()).collect();
    let oid = uqa_sql::catalog::builtin_routines::declaration_oid(
        name,
        &arguments,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .unwrap();
    FunctionBinding {
        name: name.into(),
        argument_types: arguments,
        builtin: true,
        object_id: None,
        builtin_oid: oid,
        dispatch: None,
        invocation: None,
        value_binding: None,
        resolution_error: None,
        input_collation: None,
    }
}

pub(super) fn permissions() -> BuiltinRoutinePermissions {
    let mut snapshot = crate::catalog::test_support::empty_catalog()
        .snapshot()
        .clone();
    let reader = RoleDefinition {
        oid: 100,
        object_id: [7; 16],
        revision: 1,
        name: "reader".into(),
        attributes: uqa_core::memory::OwnedSet::from([RoleAttribute::Inherit]),
        connection_limit: -1,
        password: None,
        valid_until: None,
    };
    snapshot.definitions.roles = uqa_core::memory::RetainedValue::new(
        RoleDefinitions::try_from_iter([
            ("uqa".into(), RoleDefinition::bootstrap()),
            ("reader".into(), reader),
        ])
        .unwrap(),
    );
    snapshot.definitions.builtin_routine_security = uqa_core::memory::RetainedValue::new(
        BuiltinRoutineSecurities::try_from_iter([
            (
                870,
                super::super::BuiltinRoutinePrivilegeUpdate::new(870, Vec::new())
                    .unwrap()
                    .entry,
            ),
            (
                2108,
                super::super::BuiltinRoutinePrivilegeUpdate::new(2108, Vec::new())
                    .unwrap()
                    .entry,
            ),
        ])
        .unwrap(),
    );
    BuiltinRoutinePermissions::new(CatalogReadView::new(snapshot), "reader".into())
}

#[test]
fn retained_builtin_authority_uses_the_selected_declaration_and_kind() {
    let permissions = permissions();
    for (binding, message) in [
        (
            binding("pg_catalog.lower", &["text"]),
            "permission denied for function lower",
        ),
        (
            binding("sum", &["integer"]),
            "permission denied for aggregate sum",
        ),
    ] {
        let error = permissions.require_execute(&binding).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42501"));
        assert_eq!(error.to_string(), message);
    }
    let mut retained = binding("pg_catalog.lower", &["text"]);
    retained.name = "public.upper".into();
    retained.argument_types.clear();
    let error = permissions.require_execute(&retained).unwrap_err();
    assert_eq!(error.to_string(), "permission denied for function lower");

    // The other lower overload has a different catalog identity.
    permissions
        .require_execute(&binding("lower", &["integer"]))
        .unwrap();
    let mut user = binding("public.lower", &["text"]);
    user.builtin = false;
    user.object_id = Some([4; 16]);
    permissions.require_execute(&user).unwrap();
    permissions
        .require_execute(&binding("upper", &["text"]))
        .unwrap();
}

#[test]
fn set_call_authority_infers_only_applicable_overloads_with_privileges() {
    let permissions = permissions();
    for (name, arity, window) in [
        ("count", 0, false),
        ("pg_catalog.rank", 0, true),
        ("public.sum", 1, false),
        ("sum", 2, false),
        ("lower", 1, false),
    ] {
        permissions
            .require_set_call(
                name,
                arity,
                window,
                || -> Result<Vec<Option<uqa_sql::ColumnType>>, SQLError> {
                    panic!("unexpected type inference for {name}")
                },
            )
            .unwrap();
    }
    for (argument, denied) in [
        (uqa_sql::ColumnType::Integer, true),
        (uqa_sql::ColumnType::BigInteger, false),
    ] {
        let mut inferred = false;
        let result = permissions.require_set_call(r#""pg_catalog"."sum""#, 1, false, || {
            inferred = true;
            Ok([Some(argument)])
        });
        assert!(inferred);
        assert_eq!(
            result.err().as_ref().and_then(SQLError::sqlstate),
            denied.then_some("42501")
        );
    }
}

#[test]
fn builtin_permission_snapshots_and_bootstrap_authority_are_retained() {
    let revoked = permissions();
    let authority = revoked.restricted.as_ref().unwrap();
    let allowed = BuiltinRoutinePermissions::from_roles(
        authority.roles.clone(),
        uqa_core::memory::RetainedValue::default(),
        "reader".into(),
    );
    let lower = binding("lower", &["text"]);
    allowed.require_execute(&lower).unwrap();
    assert!(revoked.require_execute(&lower).is_err());
    BuiltinRoutinePermissions::from_roles(
        authority.roles.clone(),
        authority.overrides.clone(),
        "uqa".into(),
    )
    .require_execute(&lower)
    .unwrap();
}

#[test]
fn unrestricted_builtin_authority_retains_its_acl_and_role_decision() {
    let revoked = permissions();
    let roles = &revoked.restricted.as_ref().unwrap().roles.roles;
    let reader = RoleReference::from("reader");
    let owner = RoleReference::from("uqa");
    assert!(BuiltinRoutinePermissions::try_unrestricted(roles, &reader,).is_none());
    let superuser = BuiltinRoutinePermissions::try_unrestricted(roles, &owner).unwrap();
    let mut changed_roles = (**roles).clone();
    changed_roles
        .edit("uqa", |role| {
            role.attributes.remove(&RoleAttribute::Superuser);
            Ok(())
        })
        .unwrap()
        .unwrap();
    assert!(BuiltinRoutinePermissions::try_unrestricted(&changed_roles, &owner,).is_none());
    superuser
        .require_execute(&binding("lower", &["text"]))
        .unwrap();
    assert!(BuiltinRoutinePermissions::try_unrestricted(&changed_roles, &reader).is_none());
}
