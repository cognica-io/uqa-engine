//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::ast::{
    Expr, RoleRecipient, RoleSpecification, RowCommand, RowPolicyAction, RowPolicyStmt, Statement,
};
use crate::catalog::DATABASE_NAME;

fn policy(sql: &str) -> RowPolicyStmt {
    let Statement::RowPolicy(policy) = crate::compile(sql)
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .remove(0)
    else {
        panic!("expected a row policy for {sql}");
    };
    policy
}

#[test]
fn command_and_role_defaults_match_the_policy_grammar() {
    for (scope, expected) in [
        ("", None),
        ("FOR ALL", None),
        ("FOR SELECT", Some(RowCommand::Select)),
        ("FOR INSERT", Some(RowCommand::Insert)),
        ("FOR UPDATE", Some(RowCommand::Update)),
        ("FOR DELETE", Some(RowCommand::Delete)),
    ] {
        let definition = policy(&format!("CREATE POLICY p ON t {scope}"));
        let RowPolicyAction::Create {
            command,
            permissive,
            clauses,
        } = definition.action
        else {
            panic!("expected CREATE POLICY");
        };
        assert_eq!(command, expected);
        assert!(permissive);
        assert_eq!(clauses.roles, [RoleRecipient::Public]);
        assert!(clauses.using.is_none() && clauses.with_check.is_none());
    }
}

#[test]
fn policy_predicates_and_role_keywords_survive_lowering() {
    let definition = policy(
        r#"CREATE POLICY "Mixed.Policy" ON "Private.Schema"."Entries"
        AS RESTRICTIVE FOR UPDATE TO PUBLIC, "PUBLIC", CURRENT_USER, "CURRENT_USER", SESSION_USER
        USING (v IN (SELECT permitted FROM permissions)) WITH CHECK (v > 0)"#,
    );
    assert_eq!(definition.name, "Mixed.Policy");
    assert_eq!(
        definition.table.local_relation_name().unwrap(),
        r#""Private.Schema"."Entries""#
    );
    let RowPolicyAction::Create {
        command,
        permissive,
        clauses,
    } = definition.action
    else {
        panic!("expected CREATE POLICY");
    };
    assert_eq!(command, Some(RowCommand::Update));
    assert!(!permissive);
    assert_eq!(
        clauses.roles,
        [
            RoleRecipient::Public,
            "PUBLIC".into(),
            RoleSpecification::CurrentUser.into(),
            "CURRENT_USER".into(),
            RoleSpecification::SessionUser.into(),
        ]
    );
    assert!(matches!(
        clauses.using.as_deref(),
        Some(Expr::InSubquery { .. })
    ));
    assert!(matches!(
        clauses.with_check.as_deref(),
        Some(Expr::Binary { .. })
    ));
}

#[test]
fn policy_changes_distinguish_omission_from_explicit_clauses() {
    let RowPolicyAction::Alter(roles) = policy("ALTER POLICY p ON t TO PUBLIC").action else {
        panic!("expected ALTER POLICY");
    };
    assert_eq!(roles.roles, [RoleRecipient::Public]);
    assert!(roles.using.is_none() && roles.with_check.is_none());
    let RowPolicyAction::Alter(expressions) =
        policy("ALTER POLICY p ON t WITH CHECK (false)").action
    else {
        panic!("expected ALTER POLICY");
    };
    assert!(expressions.roles.is_empty() && expressions.using.is_none());
    assert!(matches!(
        expressions.with_check.as_deref(),
        Some(Expr::Literal(_))
    ));
    let renamed = policy(r#"ALTER POLICY "Old" ON app.t RENAME TO "New""#);
    assert_eq!(
        (
            renamed.table.local_relation_name().unwrap().as_str(),
            renamed.name.as_str()
        ),
        ("app.t", "Old")
    );
    assert!(matches!(renamed.action, RowPolicyAction::Rename(name) if name == "New"));
    let dropped = policy(r#"DROP POLICY IF EXISTS "New" ON app.t CASCADE"#);
    assert_eq!(
        (
            dropped.table.local_relation_name().unwrap().as_str(),
            dropped.name.as_str()
        ),
        ("app.t", "New")
    );
    assert!(matches!(
        dropped.action,
        RowPolicyAction::Drop {
            if_exists: true,
            cascade: true
        }
    ));
}

#[test]
fn policy_commands_check_the_database_before_discarding_its_qualifier() {
    for (prefix, suffix) in [
        ("CREATE POLICY p ON", ""),
        ("ALTER POLICY p ON", "TO PUBLIC"),
        ("ALTER POLICY p ON", "RENAME TO q"),
        ("DROP POLICY IF EXISTS p ON", ""),
    ] {
        let table = r#""Mixed.Schema"."Table.With.Dot""#;
        let local = policy(&format!("{prefix} {DATABASE_NAME}.{table} {suffix}"));
        assert_eq!(local.table.catalog.as_deref(), Some(DATABASE_NAME));
        assert_eq!(local.table.local_relation_name().unwrap(), table);
        let foreign = format!(r#"{prefix} "other.db".{table} {suffix}"#);
        let target = policy(&foreign).table;
        assert_eq!(target.catalog.as_deref(), Some("other.db"));
        let error = target.local_relation_name().unwrap_err();
        assert_eq!(error.sqlstate(), Some("0A000"), "{foreign}");
        assert_eq!(
            error.to_string(),
            r#"cross-database references are not implemented: "other.db.Mixed.Schema.Table.With.Dot""#
        );
    }
}
