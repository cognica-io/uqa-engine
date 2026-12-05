//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::ast::RoleSpecification;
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
    assert!(bound.includes(|role| *role == roles["reader"].identity()));
    assert!(!bound.includes(|role| *role == replacement));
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

#[test]
fn policy_predicate_diagnostics_use_the_selected_command() {
    for (command, using, with_check, create, alter) in [
        (
            RowCommand::Insert,
            Some("true"),
            None,
            "only WITH CHECK expression allowed for INSERT",
            "only WITH CHECK expression allowed for INSERT",
        ),
        (
            RowCommand::Select,
            None,
            Some("true"),
            "WITH CHECK cannot be applied to SELECT or DELETE",
            "only USING expression allowed for SELECT, DELETE",
        ),
        (
            RowCommand::Delete,
            None,
            Some("false"),
            "WITH CHECK cannot be applied to SELECT or DELETE",
            "only USING expression allowed for SELECT, DELETE",
        ),
    ] {
        let predicate = |source| Box::new(crate::plpgsql::compile_expression_text(source).unwrap());
        let clauses = RowPolicyClauses {
            roles: vec![RoleRecipient::Public],
            using: using.map(predicate),
            with_check: with_check.map(predicate),
        };
        for (change, message) in [
            (PolicyDefinitionChange::Create, create),
            (PolicyDefinitionChange::Alter, alter),
        ] {
            let error = change.validate(Some(command), &clauses).unwrap_err();
            assert_eq!(error.sqlstate(), Some("42601"));
            assert_eq!(error.to_string(), message);
            change.validate(Some(RowCommand::Update), &clauses).unwrap();
            change.validate(None, &clauses).unwrap();
        }
    }
}
