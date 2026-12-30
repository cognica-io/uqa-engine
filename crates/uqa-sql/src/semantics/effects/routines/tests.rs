//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::{
    ast::{ColumnType, FunctionBinding, RelationPersistence, Statement},
    catalog::domain::StoredDomain,
    expr::EngineHook,
    plan::{QueryPlan, UnifiedPlan},
    routines::RoutineResolution,
    semantics::effects::QueryEffectCatalog,
    FunctionTypeResolver,
};

struct Catalog;
impl FunctionTypeResolver for Catalog {
    fn resolve_function_type(
        &self,
        _: &str,
        _: Option<&FunctionBinding>,
        _: &[Option<String>],
        _: &[Option<ColumnType>],
        _: bool,
    ) -> Result<Option<ColumnType>, SQLError> {
        Ok(None)
    }
}
impl RoutineResolution for Catalog {}
impl EngineHook for Catalog {
    fn nextval(&self, _: &str) -> Result<i64, SQLError> {
        unreachable!("effect analysis does not execute sequence functions")
    }
    fn currval(&self, _: &str) -> Result<i64, SQLError> {
        unreachable!("effect analysis does not execute sequence functions")
    }
    fn setval(&self, _: &str, _: i64, _: bool) -> Result<i64, SQLError> {
        unreachable!("effect analysis does not execute sequence functions")
    }
}
impl QueryEffectCatalog for Catalog {
    fn registered_runtime_function_may_mutate_engine(&self, _: &str) -> bool {
        false
    }
    fn domain_by_oid(&self, _: u32) -> Option<StoredDomain> {
        None
    }
    fn sequence_persistence(&self, name: &str) -> Result<Option<RelationPersistence>, SQLError> {
        if name == "denied_ids" {
            return Err(uqa_core::memory::MemoryError::SizeOverflow.into());
        }
        Ok((name == "temp_ids").then_some(RelationPersistence::Temporary))
    }
    fn table_persistence(&self, _: &str) -> Result<Option<RelationPersistence>, String> {
        Ok(Some(RelationPersistence::Permanent))
    }
    fn view_plan(&self, _: &str) -> Result<Option<QueryPlan>, SQLError> {
        Ok(None)
    }
    fn lookup_prepared(&self, _: &str) -> Option<crate::plan::SharedExecutablePlan> {
        None
    }
}

fn effects(body: &str) -> [bool; 3] {
    let Statement::CreateFunction(definition) = crate::compile(&format!(
        "CREATE FUNCTION probe() RETURNS integer LANGUAGE plpgsql AS $$ {body} $$"
    ))
    .unwrap()
    .remove(0) else {
        panic!("function declaration")
    };
    let function = crate::plpgsql::parse_function(&definition).unwrap();
    let context = QueryEffectContext {
        catalog: &Catalog,
        graph_effects: |_| Ok(false),
    };
    [
        MutabilityClassification::STATEMENT_TRANSACTION,
        MutabilityClassification::ENGINE_MUTATIONS,
        MutabilityClassification::DATABASE_WRITES,
    ]
    .map(|classification| {
        plpgsql_function_may_mutate_engine(
            &context,
            &function,
            &mut BTreeSet::new(),
            &mut BTreeSet::new(),
            classification,
        )
        .unwrap()
    })
}

#[test]
fn implicit_query_portals_require_transactions_without_becoming_database_writers() {
    for body in [
        "DECLARE rec record; BEGIN FOR rec IN SELECT v FROM items LOOP NULL; END LOOP; RETURN 1; END",
        "DECLARE rec record; BEGIN IF true THEN FOR rec IN SELECT 1 AS v LOOP EXIT; END LOOP; END IF; RETURN 1; END",
        "DECLARE c CURSOR FOR SELECT v FROM items; BEGIN FOR rec IN c LOOP NULL; END LOOP; RETURN 1; END",
        "DECLARE c refcursor; rec record; BEGIN OPEN c FOR SELECT v FROM items; FETCH c INTO rec; CLOSE c; RETURN 1; END",
    ] {
        assert_eq!(effects(body), [true, false, false], "{body}");
    }
    assert_eq!(effects("BEGIN PERFORM 1; RETURN 1; END"), [false; 3]);
}

#[test]
fn query_portals_preserve_mutation_effects_in_their_query_and_body() {
    for body in [
        "DECLARE rec record; BEGIN FOR rec IN INSERT INTO items VALUES (1) RETURNING v LOOP NULL; END LOOP; RETURN 1; END",
        "DECLARE rec record; BEGIN FOR rec IN SELECT v FROM items LOOP INSERT INTO output VALUES (rec.v); END LOOP; RETURN 1; END",
    ] {
        assert_eq!(effects(body), [true; 3], "{body}");
    }
}

#[test]
fn sequence_values_require_lock_scopes_without_reclassifying_read_only_effects() {
    for (expression, mutates) in [
        ("currval('ids')", false),
        ("lastval()", false),
        ("nextval('temp_ids')", false),
        ("setval('temp_ids',42)", false),
        ("nextval('ids')", true),
        ("setval('ids',42)", true),
    ] {
        assert_eq!(
            effects(&format!("BEGIN PERFORM {expression}; RETURN 1; END")),
            [true, mutates, false],
            "{expression}"
        );
    }
}

#[test]
fn scalar_effect_classification_borrows_nested_literals() {
    let context = QueryEffectContext {
        catalog: &Catalog,
        graph_effects: |_| Ok(false),
    };
    for sql in ["SELECT (SELECT $value)", "UPDATE t SET v = (SELECT $value)"] {
        let allocated = |text: &str| {
            let statement = crate::compile(&sql.replace("$value", &format!("'{text}'")))
                .unwrap()
                .remove(0);
            let plan = UnifiedPlan::lower(statement);
            allocation_counter::measure(|| {
                let writes = match &plan {
                    UnifiedPlan::Query(query) => {
                        super::super::query_may_mutate_engine(&context, query)
                    }
                    UnifiedPlan::Command(command) => {
                        super::super::command_payload_may_write_database(&context, command)
                    }
                };
                assert!(!writes.unwrap());
            })
            .bytes_total
        };
        assert_eq!(allocated("x"), allocated(&"x".repeat(4096)), "{sql}");
    }
}

#[test]
fn domain_constraint_changes_remain_forbidden_in_read_only_transactions() {
    let context = QueryEffectContext {
        catalog: &Catalog,
        graph_effects: |_| Ok(false),
    };
    for action in [
        "ADD CHECK (VALUE > 0) NOT VALID",
        "ADD CONSTRAINT required NOT NULL",
        "DROP CONSTRAINT IF EXISTS positive",
        "VALIDATE CONSTRAINT positive",
    ] {
        let statement = crate::compile(&format!("ALTER DOMAIN d {action}"))
            .unwrap()
            .remove(0);
        let plan = UnifiedPlan::lower(statement);
        assert_eq!(
            super::super::read_only::forbidden_command(&context, &plan).unwrap(),
            Some("ALTER DOMAIN"),
            "{action}",
        );
    }
}

#[test]
fn unparsed_procedural_statement_is_conservative_without_running_the_parser() {
    let crate::ast::Statement::CreateFunction(def) = crate::compile(
        "CREATE FUNCTION f() RETURNS void LANGUAGE plpgsql AS $$BEGIN PERFORM 1 +; END$$",
    )
    .unwrap()
    .remove(0) else {
        panic!("function")
    };
    let parsed = crate::plpgsql::parse_function_with_catalog_mode(
        &def,
        &crate::plpgsql::PlpgsqlCatalog::default(),
        crate::plpgsql::PLpgSQLCompileMode::Runtime,
    )
    .unwrap();
    let crate::plpgsql::PLpgSQLStmt::Perform { query: statement } =
        parsed.action.body[0].unlocated()
    else {
        panic!("statement")
    };
    let context = QueryEffectContext {
        catalog: &Catalog,
        graph_effects: |_| Ok(false),
    };
    let (mutates, metadata) =
        crate::parser::with_settings(crate::parser::ParserSettings::default(), || {
            embedded_statement_may_mutate_engine(
                &context,
                statement,
                &mut BTreeSet::new(),
                &mut BTreeSet::new(),
                MutabilityClassification::ENGINE_MUTATIONS,
            )
        });
    assert!(mutates.unwrap());
    assert!(metadata.notices.is_empty());
    assert!(statement.validation().is_none());
}

#[test]
fn sequence_effect_classification_preserves_catalog_admission_diagnostics() {
    let context = QueryEffectContext {
        catalog: &Catalog,
        graph_effects: |_| Ok(false),
    };
    for function in ["nextval('denied_ids')", "setval('denied_ids', 42)"] {
        let statement = crate::compile(&format!("SELECT {function}"))
            .unwrap()
            .remove(0);
        let UnifiedPlan::Query(query) = UnifiedPlan::lower(statement) else {
            panic!("query")
        };
        assert_eq!(
            super::super::query_may_write_database(&context, &query)
                .unwrap_err()
                .sqlstate(),
            Some("53200")
        );
    }
}

#[test]
fn backend_effects_follow_the_selected_operation_and_preserve_read_only_commands() {
    use crate::ast::FunctionDispatch;
    use crate::catalog::builtin_routines::BackendFunction;
    let context = QueryEffectContext {
        catalog: &Catalog,
        graph_effects: |_| panic!("backend operations never execute graph queries"),
    };
    for (operation, changes_catalog) in [
        (BackendFunction::CreateReplicationOrigin, true),
        (BackendFunction::DropReplicationOrigin, true),
        (BackendFunction::ReplicationOriginOID, false),
    ] {
        let bound = FunctionBinding::dispatched(FunctionDispatch::Backend(operation));
        let classify = |name, binding| {
            [
                MutabilityClassification::STATEMENT_TRANSACTION,
                MutabilityClassification::ENGINE_MUTATIONS,
                MutabilityClassification::DATABASE_WRITES,
            ]
            .map(|classification| {
                super::super::function_may_mutate_engine(
                    &context,
                    name,
                    binding,
                    &[],
                    &mut BTreeSet::new(),
                    &mut BTreeSet::new(),
                    classification,
                )
                .unwrap()
            })
        };
        let expected = [changes_catalog, changes_catalog, false];
        assert_eq!(classify("graph_create", Some(&bound)), expected);
        assert_eq!(classify(operation.entry().name, None), expected);
        let name = format!("pg_catalog.{}", operation.entry().name);
        assert_eq!(classify(&name, None), expected);
    }
}
