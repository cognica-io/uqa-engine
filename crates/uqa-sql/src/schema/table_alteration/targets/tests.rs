//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::catalog::resolution::RelationKind;

fn statement(sql: &str) -> AlterTableStmt {
    let crate::Statement::AlterTable(statement) = crate::compile(sql).unwrap().remove(0) else {
        panic!("expected ALTER TABLE: {sql}");
    };
    statement
}

#[test]
fn target_resolution_preserves_actual_kind_before_action_validation() {
    let statement = statement("ALTER TABLE s.items ADD COLUMN extra integer");
    let target = table_alter_target(
        RelationResolution::Found("s.items".into(), RelationKind::Sequence),
        &statement,
        &mut |_| panic!("an existing target emits no notice"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(target.kind, RelationKind::Sequence);
    assert_eq!(target.relation.qualified_name(), "s.items");
    let Err(error) = bind_table_alteration(target, statement) else {
        panic!("sequences do not accept table columns");
    };
    assert_eq!(error.sqlstate(), Some("42809"));
}

#[test]
fn missing_table_and_schema_keep_their_diagnostics_for_every_action() {
    for action in [
        "ADD COLUMN extra integer",
        "OWNER TO reader",
        "RENAME TO renamed",
    ] {
        for (name, resolution, state, message) in [
            (
                "missing",
                RelationResolution::MissingRelation,
                "42P01",
                "relation \"missing\" does not exist",
            ),
            (
                "absent.missing",
                RelationResolution::MissingSchema("absent".into()),
                "3F000",
                "schema \"absent\" does not exist",
            ),
        ] {
            let statement = statement(&format!("ALTER TABLE {name} {action}"));
            let Err(error) =
                table_alter_target(resolution, &statement, &mut |_| panic!("no IF EXISTS"))
            else {
                panic!("expected a missing source error");
            };
            assert_eq!(error.sqlstate(), Some(state));
            assert!(error.to_string().contains(message), "{error}");
        }
    }
}

#[test]
fn if_exists_emits_one_notice_for_the_local_requested_name() {
    for resolution in [
        RelationResolution::MissingRelation,
        RelationResolution::MissingSchema("absent".into()),
    ] {
        let statement = statement("ALTER TABLE IF EXISTS absent.missing ADD COLUMN extra integer");
        let mut notices = Vec::new();
        assert!(
            table_alter_target(resolution, &statement, &mut |message| notices
                .push(message.to_string()))
            .unwrap()
            .is_none()
        );
        assert_eq!(notices, ["relation \"missing\" does not exist, skipping"]);
    }
}

#[test]
fn historical_table_owner_syntax_lowers_to_both_view_kinds() {
    for (kind, expected) in [
        (RelationKind::View, crate::ast::AlterViewKind::View),
        (
            RelationKind::MaterializedView,
            crate::ast::AlterViewKind::MaterializedView,
        ),
    ] {
        let statement = statement("ALTER TABLE items OWNER TO reader");
        let target = RelationAlterTarget::from_name("s.items".into(), kind).unwrap();
        let BoundTableAlteration::View(bound) = bind_table_alteration(target, statement).unwrap()
        else {
            panic!("expected a native view owner change");
        };
        assert_eq!(bound.name, "s.items");
        assert_eq!(bound.kind, expected);
        assert!(
            matches!(bound.action, crate::ast::AlterViewAction::OwnerTo(crate::ast::RoleSpecification::Named(name)) if name == "reader")
        );
    }
}

#[test]
fn forbidden_view_actions_match_independent_postgresql_diagnostics() {
    let reference: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/parity/pg18/alter_view_actions_oracle.expected.json"
    )))
    .unwrap();
    let mut verified = 0;
    for case in reference["cases"].as_array().unwrap() {
        let expected = &case["error"];
        if expected["sqlstate"] != "42809" {
            continue;
        }
        let statement = statement(case["sql"].as_str().unwrap());
        let kind = if expected["detail"] == "This operation is not supported for views." {
            RelationKind::View
        } else {
            RelationKind::MaterializedView
        };
        let target = RelationAlterTarget::from_name(statement.table.clone(), kind).unwrap();
        let Err(SQLError::Diagnostic {
            sqlstate,
            message,
            detail,
            hint,
        }) = bind_table_alteration(target, statement)
        else {
            panic!("expected a diagnostic: {}", case["id"]);
        };
        assert_eq!(sqlstate, expected["sqlstate"], "{}", case["id"]);
        assert_eq!(message, expected["message"], "{}", case["id"]);
        assert_eq!(
            serde_json::json!(detail),
            expected["detail"],
            "{}",
            case["id"]
        );
        assert_eq!(serde_json::json!(hint), expected["hint"], "{}", case["id"]);
        verified += 1;
    }
    assert!(
        verified >= 70,
        "the captured view action cases must be retained"
    );
}

#[test]
fn row_policy_alter_actions_report_the_first_disallowed_command() {
    for (kind, physical, actions, label, plural) in [
        (
            RelationKind::View,
            CatalogRelationKind::View,
            "ADD COLUMN n integer, FORCE ROW LEVEL SECURITY",
            "ADD COLUMN",
            "views",
        ),
        (
            RelationKind::ForeignTable,
            CatalogRelationKind::ForeignTable,
            "ADD COLUMN n integer, FORCE ROW LEVEL SECURITY",
            "FORCE ROW SECURITY",
            "foreign tables",
        ),
        (
            RelationKind::Sequence,
            CatalogRelationKind::Sequence,
            "DISABLE ROW LEVEL SECURITY, ALTER COLUMN missing SET DEFAULT 1",
            "DISABLE ROW SECURITY",
            "sequences",
        ),
        (
            RelationKind::Index,
            CatalogRelationKind::PartitionedIndex,
            "NO FORCE ROW LEVEL SECURITY",
            "NO FORCE ROW SECURITY",
            "partitioned indexes",
        ),
        (
            RelationKind::Index,
            CatalogRelationKind::Index,
            "ENABLE ROW LEVEL SECURITY",
            "ENABLE ROW SECURITY",
            "indexes",
        ),
    ] {
        let sql = format!("ALTER TABLE scoped.entries {actions}");
        let target = RelationAlterTarget::from_name("scoped.entries".into(), kind)
            .unwrap()
            .with_catalog_kind(physical);
        let Err(error) = bind_table_alteration(target, statement(&sql)) else {
            panic!("expected rejected ALTER action for {sql}");
        };
        assert_eq!(error.sqlstate(), Some("42809"), "{sql}");
        assert_eq!(
            error.primary().to_string(),
            format!("ALTER action {label} cannot be performed on relation \"entries\""),
            "{sql}"
        );
        assert_eq!(
            error.detail(),
            Some(format!("This operation is not supported for {plural}.").as_str()),
            "{sql}"
        );
    }
}
