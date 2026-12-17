//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

fn relation(oid: u32) -> PreparedAnalysisDependencies {
    PreparedAnalysisDependencies {
        relations: uqa_core::memory::OwnedSet::from([oid]),
        ..Default::default()
    }
}

#[test]
fn catalog_events_match_only_selected_objects_until_global_invalidation() {
    let dependencies = PreparedAnalysisDependencies {
        relations: uqa_core::memory::OwnedSet::from([10]),
        routines: uqa_core::memory::OwnedSet::from([[7; 16]]),
    };
    assert!(PreparedCatalogChange::Relation(10).affects(&dependencies));
    assert!(!PreparedCatalogChange::Relation(11).affects(&dependencies));
    assert!(PreparedCatalogChange::Routine([7; 16]).affects(&dependencies));
    assert!(!PreparedCatalogChange::Routine([8; 16]).affects(&dependencies));
    let mut log = PreparedInvalidationLog::default();
    assert!(!log.affects(&dependencies));
    log.record(PreparedCatalogChange::Relation(11));
    assert!(!log.affects(&dependencies));
    log.record(PreparedCatalogChange::GlobalCatalog);
    assert!(log.affects(&dependencies));
    assert!(log.affects(&PreparedAnalysisDependencies::default()));
    log.record(PreparedCatalogChange::Routine([8; 16]));
    assert_eq!(log.levels[0].analysis.len(), 1);
}

#[test]
fn rollback_replays_undone_changes_without_retaining_them_for_outer_commit() {
    let mut log = PreparedInvalidationLog::default();
    log.record(PreparedCatalogChange::Relation(10));
    let mark = log.mark();
    log.record(PreparedCatalogChange::Relation(10));
    log.record(PreparedCatalogChange::Relation(20));
    let nested = log.mark();
    log.record(PreparedCatalogChange::Relation(30));
    log.release(nested);
    let undone = log.rollback_to(mark);
    for oid in [10, 20, 30] {
        assert!(undone.affects(&relation(oid)));
    }
    assert!(log.affects(&relation(10)));
    assert!(!log.affects(&relation(20)));
    assert!(!log.affects(&relation(30)));
    assert!(!log.rollback_to(mark).affects(&relation(10)));
    log.record(PreparedCatalogChange::Relation(40));
    log.release(mark);
    assert!(log.affects(&relation(40)));
}

#[test]
fn nested_transaction_commit_merges_events_into_the_current_parent_savepoint() {
    let mut parent = PreparedInvalidationLog::default();
    parent.record(PreparedCatalogChange::Relation(10));
    let mark = parent.mark();
    let mut child = PreparedInvalidationLog::default();
    child.record(PreparedCatalogChange::Relation(20));
    let _child_mark = child.mark();
    child.record(PreparedCatalogChange::GlobalCatalog);
    parent.append(child);
    assert!(parent.affects(&relation(30)));
    assert!(parent.rollback_to(mark).affects(&relation(30)));
    assert!(parent.affects(&relation(10)));
    assert!(!parent.affects(&relation(20)));
}

fn cached_entry(executable: &str) -> PreparedStatementPlan {
    use std::sync::Arc;
    use uqa_sql::{plan::UnifiedPlan, ColumnType, RowSchema};
    let lower = |sql: &str| UnifiedPlan::lower(uqa_sql::compile(sql).unwrap().remove(0));
    let source = Arc::new(lower("SELECT lower('HELLO') AS value"));
    PreparedStatementPlan {
        definition_identity: std::sync::Arc::new(()),
        composite_inputs: uqa_sql::prepared::composites::CompositeInputs::default(),
        source_plan: Arc::clone(&source).into(),
        logical_plan: source.into(),
        needs_analysis: false,
        effective_search_path: None.into(),
        dependencies: uqa_sql::prepared::dependencies::PreparedAnalysisDependencies::default()
            .into(),
        dependency_snapshot: None.into(),
        plan: Some(lower(executable).into()),
        parameter_types: Vec::new().into(),
        result_schema: Some(RowSchema::with_types(
            vec!["value".into()],
            vec![Some(ColumnType::Text)],
        )),
        source_sql: None,
        prepared_at_micros: 0,
        from_sql: true,
        generic_plans: 1,
        custom_plans: 0,
        generic_domains: uqa_sql::prepared::domains::GenericDomainInputs::default(),
        generic_cost: Some(1.0),
        total_custom_cost: 0.0,
    }
}

#[test]
fn local_acl_publication_and_peer_refresh_preserve_mixed_builtin_plans() {
    use uqa_sql::{ast::FunctionBinding, ColumnType, RowSchema, ScalarExpr};
    let mut constant = cached_entry("SELECT 'hello' AS value");
    let mut unbound = cached_entry("SELECT lower('HELLO') AS value");
    let mut mixed = cached_entry("SELECT 'hello' AS folded, upper($1) AS live");
    let source = std::sync::Arc::new(uqa_sql::plan::UnifiedPlan::lower(
        uqa_sql::compile("SELECT lower('HELLO') AS folded, upper($1) AS live")
            .unwrap()
            .remove(0),
    ));
    mixed.source_plan = std::sync::Arc::clone(&source).into();
    mixed.logical_plan = source.into();
    mixed.parameter_types = vec![Some(ColumnType::Text)].into();
    mixed.result_schema = Some(RowSchema::with_types(
        vec!["folded".into(), "live".into()],
        vec![Some(ColumnType::Text), Some(ColumnType::Text)],
    ));
    let mut executable = mixed.plan.as_deref().unwrap().clone();
    executable.rewrite_scalar_expressions(&mut |expression| {
        if let ScalarExpr::Func { binding, .. } = expression {
            *binding = Some(FunctionBinding {
                name: "pg_catalog.upper".into(),
                argument_types: vec!["text".into()],
                builtin: true,
                object_id: None,
                builtin_oid: None,
                dispatch: None,
                invocation: None,
                value_binding: None,
                resolution_error: None,
                input_collation: None,
            });
        }
    });
    mixed.plan = Some(executable.into());
    CatalogRegistryChange::BuiltinRoutinePrivileges.invalidate([
        &mut constant,
        &mut unbound,
        &mut mixed,
    ]);
    assert!(constant.plan.is_some());
    assert!(unbound.plan.is_some());
    assert!(mixed.plan.is_some());
    // Every local/peer registry refresh uses this conservative invalidator. The pinned upper call remains available for current-ACL initialization without exposing the folded lower call to a new plan.
    invalidate_execution_plans([&mut constant, &mut unbound, &mut mixed]);
    assert!(constant.plan.is_some());
    assert!(unbound.plan.is_none());
    assert!(mixed.plan.is_some());
    assert!(!constant.needs_analysis);
    assert!(!unbound.needs_analysis);
    assert!(!mixed.needs_analysis);
}

#[test]
fn definition_events_still_discard_referenced_plans_and_analysis_invalidations_win() {
    let mut referenced = cached_entry("SELECT 'hello' AS value");
    referenced.dependencies = relation(42).into();
    CatalogRegistryChange::Definitions.invalidate([&mut referenced]);
    assert!(referenced.plan.is_none());
    let mut constant = cached_entry("SELECT 'hello' AS value");
    PreparedCatalogChange::GlobalCatalog.invalidate([&mut constant]);
    assert!(constant.plan.is_none());
    assert!(constant.needs_analysis);
}

#[test]
fn undo_replays_only_the_registry_work_from_reverted_levels() {
    let mut log = PreparedInvalidationLog::default();
    let routines = crate::routines::invocation::bodies::SessionRoutineBodies::default();
    let mut constant = cached_entry("SELECT 'hello' AS value");
    let mut unbound = cached_entry("SELECT lower('HELLO') AS value");
    let outer = log.mark();
    let inner = log.mark();
    let mut child = PreparedInvalidationLog::default();
    child.record_registry(CatalogRegistryChange::Definitions);
    log.append(child);
    log.release(inner);
    log.invalidate_with_routines([&mut unbound], &routines);
    assert!(unbound.plan.is_some());
    let undone = log.rollback_to(outer);
    log.undo_with_routines([&mut unbound], &routines);
    assert!(unbound.plan.is_some());
    undone.undo_with_routines([&mut constant, &mut unbound], &routines);
    assert!(constant.plan.is_some());
    assert!(unbound.plan.is_none());
    assert!(!unbound.needs_analysis);
    assert_eq!(unbound.generic_cost, None);
}

#[test]
fn rolling_back_a_privilege_change_preserves_existing_executable_inputs() {
    let mut log = PreparedInvalidationLog::default();
    let routines = crate::routines::invocation::bodies::SessionRoutineBodies::default();
    let mut plan = cached_entry("SELECT lower('HELLO') AS value");
    log.record_registry(CatalogRegistryChange::BuiltinRoutinePrivileges);
    log.undo_with_routines([&mut plan], &routines);
    assert!(plan.plan.is_some());
    log.record_registry(CatalogRegistryChange::DomainConstraintRemoval);
    log.undo_with_routines([&mut plan], &routines);
    assert!(plan.plan.is_none());
    assert!(!plan.needs_analysis);
}
