//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::{memory::ProductionControl, CancellationToken};
use uqa_sql::{
    ast::FunctionOrderSyntax, routines::inlining::RoutinePlanExpressions, ColumnType,
    FunctionTypeResolver, ScalarExpr,
};

fn call(engine: &Engine, name: &str, value: Value) -> ScalarExpr {
    let binding = engine
        .resolve_function_overload(name, None, &[None], &[Some(ColumnType::Text)], false)
        .unwrap()
        .unwrap()
        .binding;
    ScalarExpr::Func {
        name: name.into(),
        binding: Some(binding),
        args: vec![ScalarExpr::TypedLiteral {
            value,
            ty: "text".into(),
            bound_type: Some(ColumnType::Text),
            parameter_index: None,
            collation_oid: None,
            composite_source: None,
        }],
        distinct: false,
        order_by: Vec::new(),
        order_syntax: FunctionOrderSyntax::Ordinary,
        filter: None,
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn native_routine_fold_admits_its_input_and_retains_only_the_planning_result(
    #[case] provider: Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("routine-results.db"));
    engine.sql("CREATE FUNCTION sql_identity(x text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT x'; CREATE FUNCTION plpgsql_identity(x text) RETURNS text LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN x; END'", &[]).unwrap();
    let retained = engine.query_retention_control().unwrap();
    let memory = retained.memory().child(1024 * 1024);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&memory, &original, &invoking);
    let sibling = memory.reserve(512).unwrap();
    for name in ["sql_identity", "plpgsql_identity"] {
        let expression = call(&engine, name, Value::Str("routine payload".repeat(128)));
        let expected = engine.evaluate_constant_routine(&expression).unwrap();
        let output = engine
            .evaluate_constant_routine_with_control(&expression, &control)
            .unwrap();
        assert_eq!(*output, expected, "{provider:?}: {name}");
        assert_eq!(memory.used(), sibling.bytes() + output.reserved_bytes());
        drop(output);
        assert_eq!(memory.used(), sibling.bytes());

        let large = call(&engine, name, Value::Str("x".repeat(4 * 1024 * 1024)));
        let mut result = None;
        let allocations = allocation_counter::measure(|| {
            result = Some(engine.evaluate_constant_routine_with_control(&large, &control));
        });
        assert_eq!(result.unwrap().unwrap_err().sqlstate(), Some("53200"));
        assert!(
            allocations.bytes_total < 64 * 1024,
            "{provider:?}: {allocations:?}"
        );
        assert_eq!(memory.used(), sibling.bytes());

        for cancellation in [&original, &invoking] {
            cancellation.cancel();
            assert_eq!(
                engine
                    .evaluate_constant_routine_with_control(&expression, &control)
                    .unwrap_err()
                    .sqlstate(),
                Some("57014")
            );
            cancellation.reset();
            assert_eq!(memory.used(), sibling.bytes());
        }
        assert_eq!(
            *engine
                .evaluate_constant_routine_with_control(&expression, &control)
                .unwrap(),
            expected
        );
        assert_eq!(memory.used(), sibling.bytes());
    }
    drop(sibling);
    engine.close().unwrap();
    drop(engine);
    assert_eq!(memory.used(), 0);
}

#[test]
fn strict_text_search_null_keeps_the_callers_memory_budget() {
    use uqa_sql::{
        ast::FunctionBinding,
        catalog::{
            builtin_routines::{builtin_routine_identities, CatalogScalar},
            text_search::SIMPLE_CONFIGURATION_OID,
        },
        expr::EngineHook,
    };

    let engine = Engine::new();
    let retained = engine.query_retention_control().unwrap();
    let memory = retained.memory().child(0);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&memory, &original, &invoking);
    let setup = ProductionControl::new(retained.memory(), &original, &invoking);
    for operation in [CatalogScalar::ToTSVector, CatalogScalar::ToTSQuery] {
        let procedure = builtin_routine_identities()
            .find(|routine| CatalogScalar::by_oid(i64::from(routine.oid)) == Some(operation))
            .expect("declared text search procedure");
        let binding = FunctionBinding::catalog_procedure(procedure, &setup).unwrap();
        for [config, text] in [
            [Value::Null, Value::Str("word".into())],
            [Value::Int(i64::from(SIMPLE_CONFIGURATION_OID)), Value::Null],
            [Value::Null, Value::Null],
        ] {
            let args = [(None, config), (None, text)];
            let result = engine
                .call_bound_builtin_function_with_control(&binding, &args, &control)
                .unwrap()
                .unwrap();
            assert_eq!(*result, Value::Null, "{operation:?}");
            assert_eq!(result.reserved_bytes(), 0);
            assert_eq!(memory.used(), 0);
        }
    }
}
