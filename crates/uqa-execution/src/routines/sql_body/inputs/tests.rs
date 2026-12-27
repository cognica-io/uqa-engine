//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_sql::{
    binding::statements::{StatementAnalysisOperation, StatementAnalysisScopes},
    routines::RoutineResolution,
    schema::dependencies::oid_alias::OidAliasInput,
    FunctionTypeResolver,
};

struct Catalog;
impl FunctionTypeResolver for Catalog {
    fn resolve_function_type(
        &self,
        _: &str,
        _: Option<&uqa_sql::ast::FunctionBinding>,
        _: &[Option<String>],
        _: &[Option<ColumnType>],
        _: bool,
    ) -> Result<Option<ColumnType>, SQLError> {
        Ok(None)
    }
}
impl RoutineResolution for Catalog {}
impl uqa_sql::prepared::utility::PreparedSessionMetadata for Catalog {
    fn show_result_schema(&self, _: &str) -> Result<uqa_sql::RowSchema, uqa_sql::SQLError> {
        panic!("query fixture does not read session utility descriptors");
    }
    fn portal_result_schema(&self, _: &str) -> Option<uqa_sql::RowSchema> {
        panic!("query fixture does not read portal descriptors");
    }
    fn prepared_result_schema(&self, _: &str) -> Option<uqa_sql::RowSchema> {
        panic!("query fixture does not read prepared utility descriptors");
    }
}
impl StatementAnalysisScopes for Catalog {
    fn with_scope(&self, _: StatementAnalysisOperation<'_>) -> Result<(), SQLError> {
        panic!("dependency-free fixture has no catalog freshness callbacks");
    }
}
impl OidAliasInput for Catalog {
    fn resolve_oid_alias_input(&self, _: &ColumnType, _: &str) -> Result<Option<i64>, SQLError> {
        Ok(None)
    }
}

fn context() -> PreparedDefinitionContext<'static> {
    PreparedDefinitionContext {
        types: &Catalog,
        routines: &Catalog,
        procedures: &Catalog,
        scopes: &Catalog,
        session: &Catalog,
        aliases: &Catalog,
    }
}

fn definition() -> Result<PreparedDefinition, SQLError> {
    Ok(PreparedDefinition {
        composite_inputs: uqa_sql::prepared::composites::CompositeInputs::default(),
        logical_plan: uqa_sql::plan::UnifiedPlan::lower(uqa_sql::compile("SELECT 1")?.remove(0)),
        parameter_types: vec![].into(),
        result_schema: None,
        effective_search_path: None.into(),
        dependencies: uqa_sql::prepared::dependencies::PreparedAnalysisDependencies::default()
            .into(),
        dependency_snapshot: None.into(),
    })
}

#[test]
fn retained_inputs_separate_statement_positions_concrete_types_and_definition_versions() {
    let cache = SQLRoutineInputs::default();
    let original = SQLBodyIdentity {
        input_collation: None,
        object: [1; 16],
        version: 1,
    };
    let first = cache
        .statement(original, 0, &[ColumnType::Integer], &context(), definition)
        .unwrap();
    let repeated = cache
        .statement(original, 0, &[ColumnType::Integer], &context(), || {
            panic!("input must be retained")
        })
        .unwrap();
    assert!(Arc::ptr_eq(&first, &repeated));
    for (identity, position, ty) in [
        (original, 1, ColumnType::Integer),
        (original, 0, ColumnType::BigInteger),
        (
            SQLBodyIdentity {
                version: 2,
                ..original
            },
            0,
            ColumnType::Integer,
        ),
    ] {
        let fresh = cache
            .statement(identity, position, &[ty], &context(), definition)
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &fresh));
    }
    let restored = cache
        .statement(original, 0, &[ColumnType::Integer], &context(), definition)
        .unwrap();
    assert!(
        !Arc::ptr_eq(&first, &restored),
        "rollback restores the definition, not discarded private cache state"
    );
}

#[test]
fn failed_analysis_is_retried_and_recursive_preparation_does_not_hold_the_cache_lock() {
    let cache = SQLRoutineInputs::default();
    let identity = SQLBodyIdentity {
        input_collation: None,
        object: [3; 16],
        version: 1,
    };
    assert!(cache
        .statement(identity, 0, &[], &context(), || Err(SQLError::Internal(
            "failed analysis".into()
        )))
        .is_err());
    let first = cache
        .statement(identity, 0, &[], &context(), || {
            cache.statement(identity, 1, &[], &context(), definition)?;
            definition()
        })
        .unwrap();
    let repeated = cache
        .statement(identity, 0, &[], &context(), || {
            panic!("successful analysis survives a later execution error")
        })
        .unwrap();
    assert!(Arc::ptr_eq(&first, &repeated));
}

#[test]
fn publication_and_undo_events_invalidate_only_selected_analysis_dependencies() {
    use crate::statement::prepared::invalidation::{
        PreparedCatalogChange, PreparedInvalidationLog,
    };
    let bodies = crate::routines::invocation::bodies::SessionRoutineBodies::default();
    let cache = bodies.sql_inputs();
    let identity = SQLBodyIdentity {
        input_collation: None,
        object: [5; 16],
        version: 1,
    };
    let prepare = || {
        let mut value = definition()?;
        let mut dependencies = (*value.dependencies).clone();
        dependencies.relations.insert(42);
        value.dependencies = dependencies.into();
        Ok(value)
    };
    let original = cache
        .statement(identity, 0, &[], &context(), prepare)
        .unwrap();
    PreparedCatalogChange::Relation(99).invalidate_with_routines(std::iter::empty(), &bodies);
    let unchanged = cache
        .statement(identity, 0, &[], &context(), || {
            panic!("unrelated relation")
        })
        .unwrap();
    assert!(Arc::ptr_eq(&original, &unchanged));
    let mut log = PreparedInvalidationLog::default();
    log.record(PreparedCatalogChange::Relation(42));
    log.invalidate_with_routines(std::iter::empty(), &bodies);
    let changed = cache
        .statement(identity, 0, &[], &context(), prepare)
        .unwrap();
    assert!(!Arc::ptr_eq(&original, &changed));
    log.invalidate_with_routines(std::iter::empty(), &bodies);
    let restored = cache
        .statement(identity, 0, &[], &context(), prepare)
        .unwrap();
    assert!(
        !Arc::ptr_eq(&changed, &restored),
        "transaction completion resends the same publication event"
    );
}

fn selected(entry: &PreparedStatementPlan) -> uqa_sql::prepared::planning::PreparedPlanSelection {
    let plan = entry
        .plan
        .clone()
        .unwrap_or_else(|| entry.logical_plan.clone());
    uqa_sql::prepared::planning::PreparedPlanSelection {
        plan: plan.clone(),
        update: uqa_sql::prepared::planning::PreparedPlanUpdate {
            composite_inputs: uqa_sql::prepared::composites::CompositeInputs::default(),
            reanalyzed: None,
            generic_plan: Some(plan),
            generic_domains: uqa_sql::prepared::domains::GenericDomainInputs::default(),
            generic_cost: Some(1.0),
            custom_cost: None,
        },
    }
}

#[test]
fn routine_plan_reuse_shares_executable_storage() {
    let lifetime = allocation_counter::measure(|| {
        let mut definition = definition().unwrap();
        definition
            .logical_plan
            .rewrite_scalar_expressions(&mut |node| {
                if matches!(node, uqa_sql::ScalarExpr::Literal(_)) {
                    *node = uqa_sql::ScalarExpr::Literal(uqa_core::Value::Str(
                        "x".repeat(4 * 1024 * 1024),
                    ));
                }
            });
        let statement =
            SQLRoutineStatement::new(definition.into_shared(), &ProductionControl::uncontrolled())
                .unwrap();
        let first = statement.select(|entry| Ok(selected(entry))).unwrap();
        for _ in 0..32 {
            let measured = allocation_counter::measure(|| {
                let next = statement.select(|entry| Ok(selected(entry))).unwrap();
                assert!(next.ptr_eq(&first));
            });
            assert!(measured.bytes_total < 4096, "{measured:?}");
            assert_eq!(measured.bytes_current, 0, "{measured:?}");
        }
        assert_eq!(statement.variants.snapshot().generic_plans, 33);
        drop(statement);
        assert!(matches!(&*first, uqa_sql::plan::UnifiedPlan::Query(_)));
        drop(first);
    });
    assert_eq!(lifetime.bytes_current, 0, "{lifetime:?}");
}

#[test]
fn successful_plan_selection_is_retained_but_failed_selection_does_not_change_usage() {
    let statement = SQLRoutineStatement::new(
        definition().unwrap().into_shared(),
        &ProductionControl::uncontrolled(),
    )
    .unwrap();
    for used in 0..32 {
        statement
            .select(|entry| {
                assert_eq!(entry.generic_plans, used);
                assert_eq!(entry.plan.is_some(), used != 0);
                Ok(selected(entry))
            })
            .unwrap();
    }
    assert!(statement
        .select(|_| Err(SQLError::Internal("planning failed".into())))
        .is_err());
    let current = statement.variants.snapshot();
    assert_eq!(current.generic_plans, 32);
    assert!(current.plan.is_some());
}

#[test]
fn execution_invalidation_preserves_inputs_and_rejects_reentrant_plan_publication() {
    use crate::statement::prepared::invalidation::CatalogRegistryChange;
    let bodies = crate::routines::invocation::bodies::SessionRoutineBodies::default();
    let cache = bodies.sql_inputs();
    let identity = SQLBodyIdentity {
        input_collation: None,
        object: [7; 16],
        version: 1,
    };
    let statement = cache
        .statement(identity, 0, &[], &context(), definition)
        .unwrap();
    statement.select(|entry| Ok(selected(entry))).unwrap();
    CatalogRegistryChange::BuiltinRoutinePrivileges
        .invalidate_with_routines(std::iter::empty(), &bodies);
    assert!(statement.variants.snapshot().plan.is_some());
    statement
        .select(|entry| {
            CatalogRegistryChange::Definitions
                .invalidate_with_routines(std::iter::empty(), &bodies);
            Ok(selected(entry))
        })
        .unwrap();
    let current = statement.variants.snapshot();
    assert!(current.plan.is_none());
    assert_eq!(current.generic_plans, 1);
    drop(current);
    let repeated = cache
        .statement(identity, 0, &[], &context(), || panic!("inputs survive"))
        .unwrap();
    assert!(Arc::ptr_eq(&statement, &repeated));
}

impl uqa_sql::routines::declaration::RoutineTypeCatalog for Catalog {
    fn try_describe_table(&self, _: &str) -> Result<Option<Vec<uqa_sql::ast::ColumnDef>>, String> {
        panic!("query fixture does not read procedure types");
    }
    fn resolve_catalog_column_type(&self, _: &str) -> Option<uqa_sql::ColumnType> {
        panic!("query fixture does not read procedure types");
    }
    fn resolve_catalog_column_type_name(
        &self,
        _: &str,
    ) -> Result<uqa_sql::ColumnType, uqa_sql::SQLError> {
        panic!("query fixture does not read procedure types");
    }
    fn resolve_catalog_user_type_by_oid(&self, _: u32) -> Option<uqa_sql::ColumnType> {
        panic!("query fixture does not read procedure types");
    }
    fn require_type_usage(&self, _: &uqa_sql::ColumnType) -> Result<(), uqa_sql::SQLError> {
        panic!("query fixture does not read procedure types");
    }
    fn format_type(&self, _: &uqa_sql::ColumnType) -> Result<String, uqa_sql::SQLError> {
        panic!("query fixture does not read procedure types");
    }
}
impl uqa_sql::routines::resolution::RoutineOverloadCatalog for Catalog {
    fn routine_type_snapshot(&self) -> uqa_sql::routines::resolution::RoutineTypeSnapshot {
        panic!("query fixture does not resolve procedures");
    }
    fn routine_search_path(&self) -> Vec<String> {
        panic!("query fixture does not resolve procedures");
    }
    fn has_registered_scalar_function(&self, _: &str) -> bool {
        panic!("query fixture does not resolve procedures");
    }
    fn lookup_sql_routine_candidates(
        &self,
        _: &str,
    ) -> Result<Option<Vec<uqa_sql::routines::SQLRoutine>>, uqa_sql::SQLError> {
        panic!("query fixture does not resolve procedures");
    }
    fn lookup_bound_sql_routine_candidates_by_binding(
        &self,
        _: &uqa_sql::ast::FunctionBinding,
    ) -> Option<Vec<uqa_sql::routines::SQLRoutine>> {
        panic!("query fixture does not resolve procedures");
    }
    fn lookup_bound_sql_functions_by_binding(
        &self,
        _: &uqa_sql::ast::FunctionBinding,
    ) -> Option<Vec<uqa_sql::routines::SQLRoutine>> {
        panic!("query fixture does not resolve procedures");
    }
}
