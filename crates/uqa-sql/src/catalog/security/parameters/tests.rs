//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::{
    ast::{GrantTableTarget, Statement},
    catalog::roles::{RoleDefinition, RoleMemberships, RoleReference},
};
use uqa_core::{memory::MemoryBudget, CancellationToken};

fn roles() -> RoleDefinitions {
    let owner = RoleDefinition::bootstrap();
    let other = |name: &str, number: u16| {
        let mut role = owner.clone();
        role.attributes.clear();
        role.name = name.into();
        role.oid = i64::from(number);
        role.object_id = u128::from(number).to_le_bytes();
        role
    };
    let writer = other("writer", 22_010);
    let reader = other("reader", 22_011);
    RoleDefinitions::try_from_iter([owner, writer, reader].map(|role| (role.name.clone(), role)))
        .unwrap()
}

fn apply(
    grants: &mut ParameterGrants,
    sql: &str,
    subjects: &UsageGrantRoles<'_>,
    oid: Option<u32>,
) -> Result<Option<SQLNotice>, SQLError> {
    let mut parsed = crate::compile(sql)?;
    let Statement::GrantTable(command) = parsed.pop().unwrap() else {
        panic!("expected a parameter grant")
    };
    let GrantTableTarget::Parameters { names } = &command.target else {
        panic!("expected a parameter target")
    };
    assert_eq!(names.len(), 1);
    let rights = ParameterGrants::requested(&command)?;
    let key = parameter_key_with_control(&names[0], &ProductionControl::uncontrolled())?;
    let mut notices = Vec::new();
    grants.change_acl(&key, &command, rights, subjects, &mut notices, |_| {
        Ok(oid.expect("new catalog row"))
    })?;
    Ok(notices.pop())
}

#[test]
fn parameter_grants_retain_oid_and_remove_dependent_grants() {
    let roles = roles();
    let memberships = RoleMemberships::new();
    let owner = RoleReference::from(RoleDefinition::bootstrap().name);
    let writer = RoleReference::from("writer");
    let writer_id = roles.get("writer").unwrap().identity();
    let reader_id = roles.get("reader").unwrap().identity();
    let root = UsageGrantRoles {
        roles: &roles,
        memberships: &memberships,
        current: &owner,
        grantees: &[Some(writer_id)],
    };
    let delegated = UsageGrantRoles {
        current: &writer,
        grantees: &[Some(reader_id)],
        ..root
    };
    let mut grants = ParameterGrants::new();
    let key = "lo_compat_privileges";
    let grant = "GRANT SET ON PARAMETER lo_compat_privileges TO writer WITH GRANT OPTION";
    let child = "GRANT SET ON PARAMETER lo_compat_privileges TO reader";
    let revoke = "REVOKE SET ON PARAMETER lo_compat_privileges FROM writer";
    let control = ProductionControl::uncontrolled();
    assert_eq!(
        apply(&mut grants, child, &delegated, None)
            .unwrap_err()
            .sqlstate(),
        Some("42501")
    );
    assert!(grants.is_empty());
    let oid = 19_001;
    assert!(apply(&mut grants, grant, &root, Some(oid))
        .unwrap()
        .is_none());
    apply(&mut grants, grant, &root, None).unwrap();
    apply(&mut grants, child, &delegated, None).unwrap();
    let row = grants.get(key).unwrap();
    assert_eq!(row.oid, oid);
    assert_eq!(row.acl.len(), 3);
    assert_eq!(row.acl[2].grantor, writer_id);
    assert!(grants
        .permits_set(
            "LO_COMPAT_PRIVILEGES",
            &roles,
            &memberships,
            &reader_id,
            &control
        )
        .unwrap());
    let previous = grants.clone();
    assert_eq!(
        apply(&mut grants, revoke, &root, None)
            .unwrap_err()
            .sqlstate(),
        Some("2BP01")
    );
    assert!(grants.shares_roots(&previous));
    apply(&mut grants, &format!("{revoke} CASCADE"), &root, None).unwrap();
    assert!(grants.is_empty());
    apply(&mut grants, revoke, &root, None).unwrap();
    apply(&mut grants, grant, &root, Some(19_002)).unwrap();
    assert_ne!(grants.get(key).unwrap().oid, oid);
    assert!(previous
        .permits_set(key, &roles, &memberships, &reader_id, &control)
        .unwrap());
}

#[test]
fn privilege_queries_use_canonical_keys_and_validate_modes_before_role_names() {
    let roles = roles();
    let memberships = RoleMemberships::new();
    let owner = RoleReference::from(RoleDefinition::bootstrap().name);
    let reader = RoleReference::from("reader");
    let subjects = UsageGrantRoles {
        roles: &roles,
        memberships: &memberships,
        current: &owner,
        grantees: &[None],
    };
    let mut grants = ParameterGrants::new();
    apply(
        &mut grants,
        "GRANT ALTER SYSTEM ON PARAMETER sort_mem TO PUBLIC",
        &subjects,
        Some(19_003),
    )
    .unwrap();
    assert_eq!(
        grants.keys().map(String::as_str).collect::<Vec<_>>(),
        ["work_mem"]
    );
    let control = ProductionControl::uncontrolled();
    let ask = |role: &RoleReference, args: &[Value]| {
        grants.has_privilege(args, role, &roles, &memberships, &control)
    };
    let text = |s: &str| Value::Str(s.into());
    for target in ["WORK_MEM", "SoRt_MeM"] {
        assert_eq!(
            ask(&reader, &[text(target), text("SET")]).unwrap(),
            Value::Bool(false)
        );
        assert_eq!(
            ask(
                &reader,
                &[Value::Int(989_898), text(target), text("set, AlTer SySTem")]
            )
            .unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            ask(
                &reader,
                &[
                    text("public"),
                    text(target),
                    text("ALTER SYSTEM WITH GRANT OPTION")
                ]
            )
            .unwrap(),
            Value::Bool(false)
        );
    }
    assert_eq!(
        ask(&owner, &[text("undefined"), text("SET")]).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        ask(&reader, &[text("no_role"), text("work_mem"), text("Å")])
            .unwrap_err()
            .sqlstate(),
        Some("22023")
    );
    assert_eq!(
        ask(&reader, &[text("no_role"), text("work_mem"), text("SET")])
            .unwrap_err()
            .sqlstate(),
        Some("42704")
    );
    assert_eq!(
        ask(&reader, &[Value::Null, text("work_mem"), text("invalid")]).unwrap(),
        Value::Null
    );
}

#[test]
fn parameter_metadata_and_image_restore_the_same_grant_and_reject_damaged_records() {
    use crate::catalog::security::authority::AuthorityCatalog;
    let roles = roles();
    let memory = MemoryBudget::new(1 << 18);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    let reader = roles.get("reader").unwrap().identity();
    let row = ParameterPermissions {
        oid: 22_140,
        acl: vec![BoundACLEntry {
            role: Some(reader),
            grantor: RoleIdentity::BOOTSTRAP,
            privileges: ObjectRights::of(&[Privilege::Set]),
            grant_options: ObjectRights::default(),
        }],
    };
    let text = serde_json::to_string(&row).unwrap();
    let name = "ext.private_setting";
    let mut decoded = ParameterGrants::with_budget(&memory);
    for bad_name in ["", "ext.Mixed", "sort_mem", "no_such_builtin"] {
        assert!(
            decoded.read_stored(bad_name, &text, &control).is_err(),
            "{bad_name}"
        );
    }
    for (path, value) in [
        ("/oid", serde_json::json!(0)),
        ("/acl/0/privileges", serde_json::json!(0)),
        ("/acl/0/grant_options", serde_json::json!(u16::MAX)),
    ] {
        let mut fields = serde_json::to_value(&row).unwrap();
        *fields.pointer_mut(path).unwrap() = value;
        assert!(
            decoded
                .read_stored(name, &fields.to_string(), &control)
                .is_err(),
            "{path}"
        );
    }
    let tiny = MemoryBudget::new(1);
    assert!(decoded
        .read_stored(name, &text, &ProductionControl::new(&tiny, &token, &token))
        .is_err());
    assert!(decoded.is_empty());
    assert_eq!(tiny.used(), 0);
    assert_eq!(decoded.read_stored(name, &text, &control).unwrap(), row.oid);
    assert!(decoded.read_stored(name, &text, &control).is_err());
    let mut image = Vec::new();
    decoded
        .capture(&control)
        .unwrap()
        .write_image(&mut image, &token)
        .unwrap();
    let restored = ParameterGrants::read_image(&mut image.as_slice(), &memory, &token).unwrap();
    assert_eq!(restored.get(name), Some(&row));
    let authority = AuthorityCatalog::new(&roles, &memory, &token).unwrap();
    authority.parameter_grants(&restored).unwrap();
    let before = memory.used();
    for end in 0..image.len() {
        assert!(
            ParameterGrants::read_image(&mut &image[..end], &memory, &token).is_err(),
            "{end}"
        );
    }
    assert_eq!(memory.used(), before);
    for grantor in [false, true] {
        let mut damaged = row.clone();
        let endpoint = if grantor {
            &mut damaged.acl[0].grantor
        } else {
            damaged.acl[0].role.as_mut().unwrap()
        };
        endpoint.object_id = [7; 16];
        decoded.insert(name.into(), damaged).unwrap();
        assert!(authority.parameter_grants(&decoded).is_err());
    }
}
