//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

mod constraints;
mod indexes;
mod partitions;
mod routine_types;
use crate::catalog::test_support::{empty_catalog, table_snapshot};
use uqa_core::{memory::RetainedValue, RelationIdentity};
use uqa_sql::{
    ast::{ColumnDef, TableConstraintSet},
    catalog::{
        roles::{RoleDefinition, RoleDefinitions},
        security::{BoundSchemaSecurity, BoundTableSecurity},
    },
};

pub(super) fn snapshot() -> CatalogReadSnapshot {
    let mut snapshot = empty_catalog().snapshot().clone();
    snapshot.definitions.roles = RetainedValue::new(RoleDefinitions::initial_catalog());
    snapshot.definitions.schemas = RetainedValue::new(BoundSchemaSecurity::initial_catalog());
    snapshot
}

pub(super) fn windows_until_rejected(
    catalog: &crate::catalog::CatalogReadView,
    steps: usize,
    diagnostic: &str,
) -> usize {
    use crate::catalog::test_support::NoRoutines;
    let memory = MemoryBudget::new(16 << 20);
    let cancel = CancellationToken::new();
    let mut validation = RelationshipValidation::new(catalog.clone(), &memory, &cancel);
    for window in 1..=2_000_000 {
        match validation.advance_with_steps(&NoRoutines, &NoRoutines, steps) {
            Ok(Some(next)) => validation = next,
            Ok(None) => panic!("accepted a missing relationship"),
            Err(error) => {
                assert!(error.to_string().contains(diagnostic), "{error}");
                assert_eq!(memory.used(), 0);
                return window;
            }
        }
    }
    panic!("relationship validation did not complete")
}

/// Drive the same retained lookup-service entry used by public memory and durable restore.
fn retained_binding_windows(
    catalog: &crate::catalog::CatalogReadView,
    memory: &MemoryBudget,
    token: &CancellationToken,
    steps: usize,
    stop: Option<usize>,
) -> (usize, Result<(), SQLError>) {
    use super::routine_declarations::BorrowedTypes;
    use crate::catalog::test_support::NoRoutines;
    let owner = std::sync::Arc::new(NoRoutines);
    let mut validation = RelationshipValidation::new(catalog.clone(), memory, token);
    for window in 1..=2_000_000 {
        if stop == Some(window) {
            token.cancel();
        }
        let next = if window.is_multiple_of(2) && std::sync::Arc::strong_count(&owner) > 1 {
            validation.advance_with_steps(owner.as_ref(), owner.as_ref(), steps)
        } else {
            validation.advance_with_retained_services(
                &owner,
                std::sync::Arc::as_ref,
                &BorrowedTypes(owner.as_ref()),
                steps,
            )
        };
        let result = match next {
            Ok(Some(next)) => {
                validation = next;
                continue;
            }
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        assert_eq!(std::sync::Arc::strong_count(&owner), 1);
        return (window, result);
    }
    panic!("catalog validation did not complete");
}

#[test]
fn retained_default_binding_reaches_late_scalar_nodes_and_releases_the_session() {
    use crate::catalog::CatalogReadView;
    use uqa_sql::ast::Expr;
    const WIDTH: usize = 512;
    let memory = MemoryBudget::new(2 << 20);
    let input = |bad: Option<(usize, Expr)>| {
        let mut snapshot = snapshot();
        let mut column = ColumnDef::nullable(
            "values",
            uqa_sql::ColumnType::Array(Box::new(uqa_sql::ColumnType::BigInteger)),
        );
        let mut nodes = vec![Expr::Literal(uqa_core::Value::Int(1)); WIDTH];
        if let Some((position, expression)) = bad {
            nodes[position] = expression;
        }
        column.default = Some(Expr::Array(nodes));
        snapshot.tables.insert(
            RelationIdentity::new("public", "saved"),
            table_snapshot([1; 16], vec![column], TableConstraintSet::default()),
        );
        CatalogReadView::new(snapshot)
    };
    for steps in [1, 32] {
        for (invalid, diagnostic) in [
            (
                Expr::Default,
                "invalid native default expression binding: non-scalar expression",
            ),
            (
                Expr::Column("unknown_field".into()),
                "column \"unknown_field\" does not exist",
            ),
        ] {
            let reject = |position| {
                let (windows, result) = retained_binding_windows(
                    &input(Some((position, invalid.clone()))),
                    &memory,
                    &CancellationToken::new(),
                    steps,
                    None,
                );
                let error = result.unwrap_err();
                assert!(error.to_string().contains(diagnostic), "{error}");
                assert_eq!(memory.used(), 0);
                windows
            };
            let first = reject(0);
            let last = reject(WIDTH - 1);
            eprintln!(
                "stored default {diagnostic}, {steps} steps: first {first}, last {last}, peak {}",
                memory.peak()
            );
            assert!(
                last >= first + (WIDTH - 1) / steps,
                "{steps} steps: first {first}, last {last}"
            );
        }
    }
    let (_, result) =
        retained_binding_windows(&input(None), &memory, &CancellationToken::new(), 64, None);
    result.unwrap();
    assert_eq!(memory.used(), 0);
    let denied = MemoryBudget::new(0);
    let (_, result) =
        retained_binding_windows(&input(None), &denied, &CancellationToken::new(), 64, None);
    assert_eq!(result.unwrap_err().sqlstate(), Some("53200"));
    assert_eq!(denied.used(), 0);
}

#[test]
fn retained_table_checks_coerce_each_boolean_operand_in_its_original_position() {
    use crate::catalog::CatalogReadView;
    use uqa_sql::ast::Expr;
    const WIDTH: usize = 256;
    let memory = MemoryBudget::new(2 << 20);
    for (name, chain) in [
        ("AND", Expr::And as fn(Vec<Expr>) -> Expr),
        ("OR", Expr::Or),
    ] {
        let input = |bad: Option<usize>| {
            let mut source = snapshot();
            let mut nodes = vec![Expr::Literal(uqa_core::Value::Bool(true)); WIDTH];
            if let Some(position) = bad {
                nodes[position] = Expr::Literal(uqa_core::Value::Int(1));
            }
            let mut column = ColumnDef::nullable("v", uqa_sql::ColumnType::BigInteger);
            column.check = Some(chain(nodes));
            source.tables.insert(
                RelationIdentity::new("public", "saved"),
                table_snapshot([1; 16], vec![column], TableConstraintSet::default()),
            );
            CatalogReadView::new(source)
        };
        for steps in [1, 32] {
            let reject = |position| {
                let (windows, result) = retained_binding_windows(
                    &input(Some(position)),
                    &memory,
                    &CancellationToken::new(),
                    steps,
                    None,
                );
                let error = result.unwrap_err();
                assert_eq!(error.sqlstate(), Some("42804"), "{error}");
                assert!(error.to_string().contains(name), "{error}");
                drop(error);
                assert_eq!(memory.used(), 0);
                windows
            };
            let first = reject(0);
            let last = reject(WIDTH - 1);
            assert!(
                last >= first + (WIDTH - 1) / steps,
                "{name} width {steps}: {first} vs {last}"
            );
            let (_, cancelled) = retained_binding_windows(
                &input(Some(WIDTH - 1)),
                &memory,
                &CancellationToken::new(),
                steps,
                Some(first + 2),
            );
            assert_eq!(cancelled.unwrap_err().sqlstate(), Some("57014"));
            assert_eq!(memory.used(), 0);
        }
        retained_binding_windows(&input(None), &memory, &CancellationToken::new(), 32, None)
            .1
            .unwrap();
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn a_small_stored_default_fits_the_catalog_validation_allowance() {
    use crate::catalog::{test_support::NoRoutines, CatalogReadView};
    let mut source = snapshot();
    let mut column = ColumnDef::nullable("value", uqa_sql::ColumnType::BigInteger);
    column.default = Some(uqa_sql::ast::Expr::Literal(uqa_core::Value::Int(1)));
    source.tables.insert(
        RelationIdentity::new("public", "saved"),
        table_snapshot([1; 16], vec![column], TableConstraintSet::default()),
    );
    let catalog = CatalogReadView::new(source);
    let token = CancellationToken::new();
    for allowance in [20 << 10, 24 << 10] {
        let ordinary = MemoryBudget::new(allowance);
        let mut cursor = RelationshipValidation::new(catalog.clone(), &ordinary, &token);
        while let Some(next) = cursor
            .advance_with_steps(&NoRoutines, &NoRoutines, 1)
            .unwrap()
        {
            cursor = next;
        }
        let retained = MemoryBudget::new(allowance);
        retained_binding_windows(&catalog, &retained, &token, 1, None)
            .1
            .unwrap();
        assert_eq!((ordinary.used(), retained.used()), (0, 0));
    }
}

#[test]
fn catalog_positions_are_unique_within_each_heap_and_exclude_bootstrap_slots() {
    use uqa_core::TupleLocation;
    let first = TupleLocation::new(1, 1).unwrap();
    let second = TupleLocation::new(1, 2).unwrap();
    let bootstrap = TupleLocation::new(0, 1).unwrap();
    let memory = MemoryBudget::new(64 << 10);
    let cancellation = CancellationToken::new();
    for (relation, attribute, error) in [
        (second, second, None),
        (
            first,
            second,
            Some("duplicate projected catalog tuple location"),
        ),
        (
            second,
            first,
            Some("duplicate projected catalog tuple location"),
        ),
        (
            bootstrap,
            second,
            Some("mutable catalog tuple in the bootstrap block"),
        ),
    ] {
        let mut snapshot = snapshot();
        for (name, id, relation, attribute) in [
            ("items", 1, first, first),
            ("other", 2, relation, attribute),
        ] {
            let mut table = table_snapshot(
                [id; 16],
                vec![ColumnDef::nullable("v", uqa_sql::ColumnType::Integer)],
                TableConstraintSet::default(),
            );
            let mut security =
                BoundTableSecurity::owner(uqa_core::catalog_role::RoleIdentity::BOOTSTRAP);
            security.tuple_locations.relation = Some(relation);
            security
                .tuple_locations
                .columns
                .insert("v".into(), attribute);
            table.security = std::sync::Arc::new(security).into();
            snapshot
                .tables
                .insert(RelationIdentity::new("public", name), table);
        }
        let result = validate_authority(&snapshot, &memory, &cancellation);
        match error {
            Some(message) => assert!(result.unwrap_err().to_string().contains(message)),
            None => {
                use uqa_storage::catalog::RelationCatalogPositions;
                result.unwrap();
                for (relation, attribute, valid) in [
                    (Some(second), Some(second), true),
                    (Some(first), Some(second), false),
                    (Some(second), Some(first), false),
                    (None, None, false),
                ] {
                    let ends = RelationCatalogPositions {
                        relation,
                        attribute,
                    };
                    let result =
                        crate::catalog::selection_work::inline(super::authority::validate(
                            &snapshot,
                            &memory,
                            &cancellation,
                            Some(ends),
                            &mut (),
                        ));
                    if valid {
                        result.unwrap();
                    } else {
                        assert!(result
                            .unwrap_err()
                            .to_string()
                            .contains("outside the captured catalog heap"));
                    }
                }
            }
        }
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn empty_captured_heaps_only_allow_declarations_within_their_allocated_positions() {
    use uqa_core::TupleLocation;
    use uqa_storage::catalog::RelationCatalogPositions;
    let memory = MemoryBudget::new(64 << 10);
    let cancellation = CancellationToken::new();
    let check = |snapshot: &CatalogReadSnapshot, ends| {
        crate::catalog::selection_work::inline(super::authority::validate(
            snapshot,
            &memory,
            &cancellation,
            Some(ends),
            &mut (),
        ))
    };
    let mut snapshot = snapshot();
    let empty = RelationCatalogPositions::default();
    check(&snapshot, empty).unwrap();
    let name = RelationIdentity::new("public", "no_columns");
    let mut table = table_snapshot([1; 16], vec![], TableConstraintSet::default());
    snapshot.tables.insert(name.clone(), table.clone());
    assert!(check(&snapshot, empty)
        .unwrap_err()
        .to_string()
        .contains("missing captured relation tuple location"));
    let mut security = BoundTableSecurity::owner(uqa_core::catalog_role::RoleIdentity::BOOTSTRAP);
    let relation = TupleLocation::new(1, 1);
    security.tuple_locations.relation = relation;
    table.security = std::sync::Arc::new(security).into();
    snapshot.tables.insert(name, table);
    check(
        &snapshot,
        RelationCatalogPositions {
            relation,
            attribute: None,
        },
    )
    .unwrap();
    assert!(check(&snapshot, empty)
        .unwrap_err()
        .to_string()
        .contains("outside the captured catalog heap"));
    assert_eq!(memory.used(), 0);
}

#[test]
fn a_stored_system_acl_requires_a_location_even_when_both_heaps_are_empty() {
    use uqa_sql::catalog::security::system_relations::{SystemACL, SystemRelationSecurity};
    let mut snapshot = snapshot();
    let security = SystemRelationSecurity {
        table: Some(SystemACL {
            revision: [1; 16],
            acl: Vec::new(),
            location: None,
        }),
        ..SystemRelationSecurity::default()
    };
    RetainedValue::make_mut(&mut snapshot.definitions.system_relation_security)
        .insert(
            RelationIdentity::new("pg_catalog", "pg_namespace"),
            security,
        )
        .unwrap();
    let memory = MemoryBudget::new(64 << 10);
    let cancellation = CancellationToken::new();
    let result = crate::catalog::selection_work::inline(super::authority::validate(
        &snapshot,
        &memory,
        &cancellation,
        Some(uqa_storage::catalog::RelationCatalogPositions::default()),
        &mut (),
    ));
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("missing captured catalog tuple location"));
    assert_eq!(memory.used(), 0);
}

#[test]
fn native_catalog_authority_rejects_missing_and_recreated_table_owners() {
    let mut snapshot = snapshot();
    let memory = MemoryBudget::new(64 << 10);
    let cancellation = CancellationToken::new();
    let mut role = RoleDefinition::bootstrap();
    role.oid = 20000;
    role.object_id = [20; 16];
    role.name = "owner".into();
    RetainedValue::make_mut(&mut snapshot.definitions.roles)
        .insert(role.name.clone(), role.clone())
        .unwrap();
    let mut table = table_snapshot(
        [1; 16],
        vec![ColumnDef::nullable("value", uqa_sql::ColumnType::Integer)],
        TableConstraintSet::default(),
    );
    table.security = std::sync::Arc::new(BoundTableSecurity::owner(role.identity())).into();
    snapshot
        .tables
        .insert(RelationIdentity::new("public", "items"), table);
    validate_authority(&snapshot, &memory, &cancellation).unwrap();
    RetainedValue::make_mut(&mut snapshot.definitions.roles)
        .remove("owner")
        .unwrap();
    assert!(validate_authority(&snapshot, &memory, &cancellation).is_err());
    role.object_id = [21; 16];
    RetainedValue::make_mut(&mut snapshot.definitions.roles)
        .insert(role.name.clone(), role)
        .unwrap();
    assert!(validate_authority(&snapshot, &memory, &cancellation).is_err());
    assert_eq!(memory.used(), 0);
}

#[test]
fn native_role_defaults_require_the_original_role_even_when_the_oid_is_reused() {
    use uqa_sql::catalog::roles::settings::{RoleSettingKey, RoleSettingValues};

    let mut snapshot = snapshot();
    let memory = MemoryBudget::new(64 << 10);
    let cancellation = CancellationToken::new();
    let mut login = RoleDefinition::bootstrap();
    login.oid = 20000;
    login.object_id = [20; 16];
    login.name = "saved_login".into();
    let key = RoleSettingKey {
        database: 0,
        role: Some(login.identity()),
    };
    RetainedValue::make_mut(&mut snapshot.definitions.role_settings)
        .insert(
            key,
            RoleSettingValues(vec![("work_mem".into(), "8MB".into())]),
        )
        .unwrap();
    assert!(validate_authority(&snapshot, &memory, &cancellation).is_err());
    RetainedValue::make_mut(&mut snapshot.definitions.roles)
        .insert(login.name.clone(), login.clone())
        .unwrap();
    validate_authority(&snapshot, &memory, &cancellation).unwrap();
    login.object_id = [21; 16];
    RetainedValue::make_mut(&mut snapshot.definitions.roles)
        .insert(login.name.clone(), login)
        .unwrap();
    assert!(validate_authority(&snapshot, &memory, &cancellation).is_err());
    assert_eq!(memory.used(), 0);
}

#[test]
fn native_catalog_authority_validation_is_read_only_and_cancellation_releases_workspace() {
    let snapshot = snapshot();
    let memory = MemoryBudget::new(64 << 10);
    let cancellation = CancellationToken::new();
    validate_authority(&snapshot, &memory, &cancellation).unwrap();
    assert_eq!(memory.used(), 0);
    assert_eq!(
        *snapshot.definitions.roles,
        RoleDefinitions::initial_catalog()
    );
    cancellation.cancel();
    assert!(validate_authority(&snapshot, &memory, &cancellation).is_err());
    assert_eq!(memory.used(), 0);
}

fn typed_snapshot() -> CatalogReadSnapshot {
    let mut snapshot = snapshot();
    let definition = uqa_sql::catalog::enum_type::StoredEnum {
        object_id: [7; 16],
        oid: 25_000,
        array_oid: 25_001,
        array_name: "_mood".into(),
        identity: RelationIdentity::new("public", "mood"),
        owner: uqa_sql::catalog::roles::RoleIdentity::BOOTSTRAP,
        labels: Vec::new(),
        usage_acl: None,
    };
    let table = table_snapshot(
        [8; 16],
        vec![ColumnDef::nullable("value", definition.column_type())],
        TableConstraintSet::default(),
    );
    RetainedValue::make_mut(&mut snapshot.definitions.enums)
        .insert("public.mood".into(), definition)
        .unwrap();
    snapshot
        .tables
        .insert(RelationIdentity::new("public", "items"), table);
    snapshot
}

#[test]
fn native_catalog_types_reject_missing_and_replaced_column_type_identities() {
    let mut snapshot = typed_snapshot();
    let memory = MemoryBudget::new(64 << 10);
    let cancellation = CancellationToken::new();
    validate_types(&snapshot, &memory, &cancellation).unwrap();
    let mut definition = snapshot
        .definitions
        .enums
        .get("public.mood")
        .unwrap()
        .clone();
    RetainedValue::make_mut(&mut snapshot.definitions.enums)
        .remove("public.mood")
        .unwrap();
    assert!(validate_types(&snapshot, &memory, &cancellation).is_err());
    definition.oid += 2;
    definition.array_oid += 2;
    RetainedValue::make_mut(&mut snapshot.definitions.enums)
        .insert("public.mood".into(), definition)
        .unwrap();
    assert!(validate_types(&snapshot, &memory, &cancellation).is_err());
    assert_eq!(memory.used(), 0);
}

#[test]
fn native_catalog_types_reject_cross_owner_row_type_collisions() {
    let mut snapshot = typed_snapshot();
    let memory = MemoryBudget::new(64 << 10);
    let cancellation = CancellationToken::new();
    let table = snapshot
        .tables
        .get_mut(&RelationIdentity::new("public", "items"))
        .unwrap();
    table.catalog_oids.row_type = Some(25_001);
    assert!(validate_types(&snapshot, &memory, &cancellation).is_err());
    assert_eq!(memory.used(), 0);
}

#[test]
fn native_catalog_types_retire_workspace_on_quota_denial_and_cancellation() {
    let snapshot = typed_snapshot();
    let cancellation = CancellationToken::new();
    let empty = MemoryBudget::new(0);
    assert!(validate_types(&snapshot, &empty, &cancellation).is_err());
    let memory = MemoryBudget::new(64 << 10);
    cancellation.cancel();
    assert!(validate_types(&snapshot, &memory, &cancellation).is_err());
    assert_eq!(memory.used(), 0);
}

fn subquery_rule(condition: &str, scalar_slot: Option<usize>) -> crate::catalog::CatalogReadView {
    use crate::catalog::CatalogReadView;
    use uqa_sql::{
        ast::{EventEnableMode, Statement},
        catalog::events::{RuleConditionBinding, RuleDependencies, StoredRule},
        plan::ExpressionPlan,
    };
    let mut source = snapshot();
    let owner = RelationIdentity::new("public", "saved");
    source.tables.insert(
        owner.clone(),
        table_snapshot(
            [1; 16],
            vec![ColumnDef::nullable(
                "value",
                uqa_sql::ColumnType::BigInteger,
            )],
            TableConstraintSet::default(),
        ),
    );
    let Statement::CreateRule(definition) = uqa_sql::compile(&format!(
        "CREATE RULE saved_check AS ON UPDATE TO public.saved WHERE {condition} DO NOTHING"
    ))
    .unwrap()
    .remove(0) else {
        panic!("rule")
    };
    let mut plan = ExpressionPlan::lower(definition.condition.clone().unwrap());
    if let Some(slot) = scalar_slot {
        assert!(matches!(
            plan.scalar,
            uqa_sql::ScalarExpr::ScalarSubquery(0)
        ));
        plan.scalar = uqa_sql::ScalarExpr::ScalarSubquery(slot);
    }
    let binding = RuleConditionBinding::for_event(&["value".into()], definition.event);
    RetainedValue::make_mut(&mut source.definitions.rules)
        .insert_event(
            owner,
            "saved_check".into(),
            StoredRule {
                definition,
                condition_plan: Some(plan),
                condition_binding: Some(binding),
                enabled: EventEnableMode::default(),
                dependencies: Some(RuleDependencies::default()),
                catalog_oid: Some(31_000),
            },
        )
        .unwrap();
    CatalogReadView::new(source)
}

#[test]
fn a_small_subquery_rule_fits_the_ordinary_catalog_validation_allowance() {
    use crate::catalog::{test_support::NoRoutines, CatalogReadView};
    let token = CancellationToken::new();
    let validate = |catalog: &CatalogReadView, memory: &MemoryBudget| {
        let mut cursor = RelationshipValidation::new(catalog.clone(), memory, &token);
        loop {
            match cursor.advance_with_steps(&NoRoutines, &NoRoutines, 1) {
                Ok(Some(next)) => cursor = next,
                finished => break finished.map(|_| ()),
            }
        }
    };
    let catalog = subquery_rule("EXISTS (VALUES (1))", None);
    for kib in [8, 12, 16, 20, 24, 32, 64] {
        let ordinary = MemoryBudget::new(kib << 10);
        let expected =
            validate(&catalog, &ordinary).map_err(|error| error.sqlstate().unwrap().to_owned());
        assert_eq!(expected.is_ok(), kib >= 20, "{kib} KiB");
        let retained = MemoryBudget::new(kib << 10);
        let actual = retained_binding_windows(&catalog, &retained, &token, 1, None)
            .1
            .map_err(|error| error.sqlstate().unwrap().to_owned());
        assert_eq!(expected, actual, "{kib} KiB");
        assert_eq!((ordinary.used(), retained.used()), (0, 0));
    }
    for slot in [0, 1] {
        let memory = MemoryBudget::new((24 << 10) + 128);
        let catalog = subquery_rule("(SELECT true)", Some(slot));
        let result = validate(&catalog, &memory);
        assert_eq!(memory.used(), 0);
        let (windows, resumed) = retained_binding_windows(&catalog, &memory, &token, 1, None);
        let diagnostic = |result: &Result<(), SQLError>| {
            result
                .as_ref()
                .err()
                .map(|error| (error.sqlstate().map(str::to_owned), error.to_string()))
        };
        assert_eq!(diagnostic(&resumed), diagnostic(&result));
        assert_eq!(memory.used(), 0);
        if slot == 0 {
            result.unwrap();
        } else {
            let cancelled = CancellationToken::new();
            let (_, interrupted) =
                retained_binding_windows(&catalog, &memory, &cancelled, 1, Some(windows));
            assert!(matches!(interrupted, Err(SQLError::Cancelled(_))));
            assert_eq!(memory.used(), 0);
            let error = result.unwrap_err();
            assert_eq!(error.sqlstate(), Some("XX000"));
            assert_eq!(
                error.to_string(),
                "scalar subquery slot is outside its plan"
            );
        }
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn orphan_model_statistics_fail_without_any_installed_packages() {
    use std::num::NonZeroU32;
    use uqa_sql::catalog::extensions::{ModelStatistics, SectionStatistics, StoredModelStatistics};
    let mut source = snapshot();
    let mut stats = ModelStatistics::new();
    let oid = NonZeroU32::MIN;
    stats
        .insert(
            oid.to_string(),
            StoredModelStatistics {
                oid,
                object_id: [1; 16],
                index_generation: [2; 16],
                generation: [3; 16],
                sections: vec![SectionStatistics {
                    section: oid,
                    records: 0,
                    key_bytes: 0,
                    value_bytes: 0,
                }],
            },
        )
        .unwrap();
    source.definitions.model_statistics = RetainedValue::new(stats);
    let error = super::extensions::validate(
        &crate::catalog::CatalogReadView::new(source),
        &MemoryBudget::new(2 << 20),
        &CancellationToken::new(),
    )
    .unwrap_err();
    assert_eq!(error.sqlstate(), Some("XX001"));
    assert!(
        error.to_string().contains("orphan model statistics"),
        "{error}"
    );
}
