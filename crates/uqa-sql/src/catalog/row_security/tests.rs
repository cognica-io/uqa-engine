//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::ast::{RoleSpecification, RowPolicyAction, Statement};
use crate::catalog::roles::{RoleDefinition, RoleReference};

struct Session;

impl RoleReferenceNames for Session {
    fn current_role(&self) -> RoleReference {
        "reader".into()
    }
    fn session_role(&self) -> RoleReference {
        "owner".into()
    }
    fn outer_role(&self) -> RoleReference {
        self.current_role()
    }
}

#[test]
fn policy_roles_bind_in_order_and_keep_the_selected_incarnation() {
    let roles =
        RoleDefinitions::try_from_iter(["reader", "owner", "PUBLIC"].into_iter().enumerate().map(
            |(i, name)| {
                let mut role = RoleDefinition::bootstrap();
                role.name = name.into();
                role.oid = 30_000 + i64::try_from(i).unwrap();
                role.object_id = [u8::try_from(i + 1).unwrap(); 16];
                (role.name.clone(), role)
            },
        ))
        .unwrap();
    let mut notices = Vec::new();
    let mut bind = |recipients: &[RoleRecipient]| {
        PolicyRoles::bind(recipients, &Session, &roles, |notice| notices.push(notice))
    };
    let bound = bind(&[
        RoleSpecification::CurrentUser.into(),
        "PUBLIC".into(),
        RoleSpecification::SessionUser.into(),
        "reader".into(),
    ])
    .unwrap();
    assert_eq!(
        bound,
        PolicyRoles::Roles(
            ["reader", "PUBLIC", "owner", "reader"]
                .map(|name| roles[name].identity())
                .into()
        )
    );
    let mut replacement = roles["reader"].identity();
    replacement.object_id[0] += 1;
    let contains = |target| {
        bound
            .try_includes(|role| Ok::<_, std::convert::Infallible>(*role == target))
            .unwrap()
    };
    assert!(contains(roles["reader"].identity()));
    assert!(!contains(replacement));
    assert_eq!(
        bind(&["missing".into(), RoleRecipient::Public])
            .unwrap_err()
            .sqlstate(),
        Some("42704")
    );
    assert_eq!(
        bind(&[RoleRecipient::Public, "missing".into()]).unwrap(),
        PolicyRoles::Public
    );
    assert_eq!(bind(&[]).unwrap(), PolicyRoles::Public);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].sqlstate, "22023");
    assert_eq!(
        notices[0].hint.as_deref(),
        Some("All roles are members of the PUBLIC role.")
    );
}

fn qualifier_names<'a>(qualifiers: &[PolicyQualifier<'a>]) -> Vec<&'a str> {
    qualifiers.iter().map(|qualifier| qualifier.name).collect()
}

fn ordering_policies(recipient: RoleIdentity) -> TableRowSecurity {
    use uqa_core::Value;

    let condition = |value| {
        let value = Value::Bool(value);
        Some(Box::new(StoredPolicyPredicate {
            catalog_node: crate::catalog::node_tree::constant(
                &value,
                &crate::ColumnType::Boolean,
                None,
                None,
            )
            .unwrap()
            .to_string(),
            expression: Expr::Literal(value),
            owner: PolicyRange {
                name: "public.entries".into(),
                relation_oid: 1,
                columns: vec![],
            },
            sources: vec![],
            dependencies: vec![],
        }))
    };
    let policy = |name: &str, permissive, command, roles, using, with_check| StoredRowPolicy {
        oid: 0,
        name: name.into(),
        permissive,
        command,
        roles,
        using,
        with_check,
    };
    let roles = PolicyRoles::Roles(vec![recipient]);
    TableRowSecurity {
        enabled: true,
        forced: false,
        policies: vec![
            policy(
                "a",
                true,
                None,
                roles.clone(),
                condition(false),
                condition(true),
            ),
            policy("b", false, None, PolicyRoles::Public, condition(true), None),
            policy(
                "d",
                false,
                Some(RowCommand::Update),
                PolicyRoles::Public,
                condition(true),
                None,
            ),
            policy(
                "c",
                true,
                Some(RowCommand::Update),
                roles,
                condition(true),
                None,
            ),
            policy("empty", true, None, PolicyRoles::Public, None, None),
        ],
    }
}

#[test]
fn qualifiers_select_the_command_roles_and_expression_before_ordering() {
    use uqa_core::{memory::ProductionControl, Value};

    let recipient = RoleDefinition::bootstrap().identity();
    let security = ordering_policies(recipient);
    let control = ProductionControl::uncontrolled();
    let select = security
        .qualifiers(
            RowCommand::Select,
            PolicyPredicate::Using,
            |_| Ok(false),
            &control,
        )
        .unwrap();
    assert!(select.permissive.is_empty());
    assert_eq!(select.restrictive.len(), 1);
    assert_eq!(select.restrictive[0].name, "b");
    let check = security
        .qualifiers(
            RowCommand::Update,
            PolicyPredicate::WithCheck,
            |role| Ok(*role == recipient),
            &control,
        )
        .unwrap();
    assert_eq!(qualifier_names(&check.permissive), ["c", "a"]);
    assert_eq!(qualifier_names(&check.restrictive), ["b", "d"]);
    for qualifier in check.permissive.iter().chain(check.restrictive.iter()) {
        assert!(matches!(
            qualifier.expression.expression,
            Expr::Literal(Value::Bool(true))
        ));
    }
    let using = |command| {
        security
            .qualifiers(
                command,
                PolicyPredicate::Using,
                |role| Ok(*role == recipient),
                &control,
            )
            .unwrap()
    };
    let update = using(RowCommand::Update);
    let read = using(RowCommand::Select);
    let clauses = PolicyQualifiers::using_clauses([&update, &read], &control).unwrap();
    assert_eq!(
        clauses
            .iter()
            .map(|clause| qualifier_names(clause))
            .collect::<Vec<_>>(),
        [vec!["b"], vec!["c", "a"], vec!["a"]]
    );
    let denied = PolicyQualifiers::using_clauses([&select], &control).unwrap();
    assert_eq!(denied.len(), 1);
    assert!(denied[0].is_empty());
    let checks = PolicyQualifiers::check_clauses([&check, &read], &control).unwrap();
    assert_eq!(
        checks
            .iter()
            .map(|clause| (clause.policy, qualifier_names(clause.alternatives)))
            .collect::<Vec<_>>(),
        [
            (None, vec!["c", "a"]),
            (Some("b"), vec!["b"]),
            (Some("d"), vec!["d"]),
            (None, vec!["a"])
        ]
    );
    let denied = PolicyQualifiers::check_clauses([&select], &control).unwrap();
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0].policy, None);
    assert!(denied[0].alternatives.is_empty());
}

#[test]
fn policy_predicate_diagnostics_use_the_selected_command() {
    for (scope, predicate, create, alter) in [
        (
            "INSERT",
            "USING (true)",
            "only WITH CHECK expression allowed for INSERT",
            "only WITH CHECK expression allowed for INSERT",
        ),
        (
            "SELECT",
            "WITH CHECK (true)",
            "WITH CHECK cannot be applied to SELECT or DELETE",
            "only USING expression allowed for SELECT, DELETE",
        ),
        (
            "DELETE",
            "WITH CHECK (false)",
            "WITH CHECK cannot be applied to SELECT or DELETE",
            "only USING expression allowed for SELECT, DELETE",
        ),
    ] {
        let sql = format!("CREATE POLICY p ON t FOR {scope} {predicate}");
        let Statement::RowPolicy(policy) = crate::compile(&sql).unwrap().remove(0) else {
            unreachable!()
        };
        let RowPolicyAction::Create {
            command, clauses, ..
        } = policy.action
        else {
            unreachable!()
        };
        for (change, message) in [
            (PolicyDefinitionChange::Create, create),
            (PolicyDefinitionChange::Alter, alter),
        ] {
            let error = change.validate(command, &clauses).unwrap_err();
            assert_eq!(error.sqlstate(), Some("42601"));
            assert_eq!(error.to_string(), message);
            change.validate(Some(RowCommand::Update), &clauses).unwrap();
            change.validate(None, &clauses).unwrap();
        }
    }
}

#[test]
fn policy_status_uses_role_attributes_inherited_ownership_and_referential_context() {
    use crate::ast::{RoleAttribute, RoleMembershipOptions};
    use crate::catalog::roles::{memberships::test_support::insert_membership, RoleMemberships};
    use uqa_core::memory::ProductionControl;

    let roles = RoleDefinitions::try_from_iter(
        ["owner", "member", "reader", "bypass", "superuser"]
            .into_iter()
            .enumerate()
            .map(|(index, name)| {
                let mut role = RoleDefinition::bootstrap();
                role.name = name.into();
                role.oid += i64::try_from(index + 1).unwrap();
                role.object_id = [u8::try_from(index + 1).unwrap(); 16];
                role.attributes = match name {
                    "bypass" => [RoleAttribute::BypassRLS].into_iter().collect(),
                    "superuser" => [RoleAttribute::Superuser].into_iter().collect(),
                    _ => uqa_core::memory::OwnedSet::new(),
                };
                (role.name.clone(), role)
            }),
    )
    .unwrap();
    let mut memberships = RoleMemberships::new();
    insert_membership(
        &mut memberships,
        "owner",
        "member",
        "superuser",
        RoleMembershipOptions {
            inherit: Some(true),
            ..Default::default()
        },
        &roles,
    )
    .unwrap();
    let status = |subject: &str, enabled, forced, referential| {
        TableRowSecurity {
            enabled,
            forced,
            policies: Vec::new(),
        }
        .status(
            roles["owner"].identity(),
            subject,
            &roles,
            &memberships,
            referential,
            &ProductionControl::uncontrolled(),
        )
        .unwrap()
    };
    for subject in ["owner", "member", "reader", "bypass", "superuser"] {
        assert_eq!(
            status(subject, false, true, false),
            RowSecurityStatus::Disabled
        );
    }
    for subject in ["owner", "member"] {
        assert_eq!(
            status(subject, true, false, false),
            RowSecurityStatus::Bypassed
        );
        assert_eq!(
            status(subject, true, true, false),
            RowSecurityStatus::Enforced { owner: true }
        );
        assert_eq!(
            status(subject, true, true, true),
            RowSecurityStatus::Bypassed
        );
    }
    for subject in ["bypass", "superuser"] {
        assert_eq!(
            status(subject, true, true, false),
            RowSecurityStatus::Bypassed
        );
    }
    for referential in [false, true] {
        assert_eq!(
            status("reader", true, true, referential),
            RowSecurityStatus::Enforced { owner: false }
        );
    }
}
