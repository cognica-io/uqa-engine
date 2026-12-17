//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    AlterForeignTableAction, AlterForeignTableStmt, AlterSequence, ColumnType, CreateFunction,
    CreateTrigger, Expr, FunctionBinding, FunctionBody, FunctionDispatch, FunctionParallel,
    FunctionParam, FunctionParamMode, FunctionReturns, FunctionVolatility, RangeFunctionOperation,
    RangeSubtype, RelationPersistence, RoutineACLEntry, RoutineInvocationBinding,
    RoutineSecurityAttributes, RoutineVariadicMode, SequenceLifecycle, SequenceRestart, Statement,
    TriggerDeferrability,
};

#[test]
fn stored_operator_dispatch_requires_a_matching_catalog_kernel() {
    let different = FunctionDispatch::IndexBuildPhaseName
        .fixed_procedure_oid()
        .unwrap();
    let wrong = FunctionBinding::dispatched(FunctionDispatch::OperatorProcedure(different));
    let bytes = serde_json::to_vec(&wrong).unwrap();
    assert!(serde_json::from_slice::<FunctionBinding>(&bytes).is_err());

    let selected = crate::catalog::operators::OPERATORS
        .iter()
        .find_map(|operator| crate::catalog::operators::procedure_oid(i64::from(operator.function)))
        .unwrap();
    let valid = FunctionBinding::dispatched(FunctionDispatch::OperatorProcedure(selected));
    let bytes = serde_json::to_vec(&valid).unwrap();
    assert_eq!(
        serde_json::from_slice::<FunctionBinding>(&bytes).unwrap(),
        valid
    );
}

#[test]
fn reg_alias_scalar_and_array_names_preserve_type_identity() {
    assert_eq!(
        ColumnType::from_sql_name("pg_catalog.regclass").unwrap(),
        ColumnType::Regclass
    );
    assert_eq!(
        ColumnType::from_sql_name("_regclass").unwrap(),
        ColumnType::Array(Box::new(ColumnType::Regclass))
    );
    assert_eq!(ColumnType::Regclass.sql_name(), "regclass");
    assert_eq!(
        ColumnType::from_sql_name("pg_catalog.regprocedure").unwrap(),
        ColumnType::Regprocedure
    );
    assert_eq!(
        ColumnType::from_sql_name("_regprocedure").unwrap(),
        ColumnType::Array(Box::new(ColumnType::Regprocedure))
    );
    assert_eq!(ColumnType::Regprocedure.sql_name(), "regprocedure");
    assert_eq!(
        ColumnType::from_sql_name("pg_catalog.regrole").unwrap(),
        ColumnType::Regrole
    );
    assert_eq!(
        ColumnType::from_sql_name("_regrole").unwrap(),
        ColumnType::Array(Box::new(ColumnType::Regrole))
    );
    assert_eq!(ColumnType::Regrole.sql_name(), "regrole");
}

#[test]
fn catalog_type_identifiers_preserve_quoting_and_catalog_modifier_semantics() {
    use super::IntervalFields;

    for (name, expected) in [
        ("pg_catalog.int4", ColumnType::Integer),
        ("\"pg_catalog\".\"int4\"", ColumnType::Integer),
        ("PG_CATALOG.INT4", ColumnType::Integer),
        ("pg_catalog.\"char\"", ColumnType::InternalChar),
        ("character", ColumnType::Character(1)),
        ("pg_catalog.varchar(2)", ColumnType::Varchar(Some(2))),
        (
            "pg_catalog._int4",
            ColumnType::Array(Box::new(ColumnType::Integer)),
        ),
        (
            "pg_catalog.interval(8)",
            ColumnType::IntervalWithFields {
                fields: IntervalFields::Day,
                precision: None,
            },
        ),
        (
            "\"pg_catalog\".\"interval\"(32767,3)",
            ColumnType::IntervalWithFields {
                fields: IntervalFields::All,
                precision: Some(3),
            },
        ),
    ] {
        assert_eq!(ColumnType::from_sql_name(name).unwrap(), expected, "{name}");
    }
    // Qualified identifiers name pg_type entries; keyword aliases are parser syntax.
    for name in [
        "pg_catalog.integer",
        "pg_catalog.boolean",
        "pg_catalog.\"TEXT\"",
        "\"integer\"",
    ] {
        assert!(ColumnType::from_sql_name(name).is_err(), "{name}");
    }
}

#[test]
fn current_routine_acl_entries_require_explicit_bound_endpoints() {
    let owner = uqa_core::catalog_role::RoleIdentity::BOOTSTRAP;
    let entry: RoutineACLEntry = serde_json::from_value(serde_json::json!({
        "role": null, "grantor": owner, "grant_option": false
    }))
    .unwrap();
    assert_eq!(entry.role, None);
    assert_eq!(entry.grantor, owner);
    for value in [
        serde_json::json!({"grantor": owner, "grant_option": false}),
        serde_json::json!({"role": null, "grant_option": false}),
        serde_json::json!({"role": "routine_caller", "grantor": owner, "grant_option": false}),
    ] {
        assert!(serde_json::from_value::<RoutineACLEntry>(value).is_err());
    }
}

#[test]
fn historical_unbound_routine_declarations_accept_only_an_empty_owner_marker() {
    let Statement::CreateFunction(definition) =
        crate::compile("CREATE FUNCTION f() RETURNS int RETURN 7")
            .unwrap()
            .remove(0)
    else {
        unreachable!()
    };
    let mut json = serde_json::to_value(definition).unwrap();
    json["owner"] = "".into();
    assert!(serde_json::from_value::<CreateFunction>(json.clone())
        .unwrap()
        .owner
        .is_none());
    json["owner"] = "uqa".into();
    assert!(serde_json::from_value::<CreateFunction>(json).is_err());
}

#[test]
fn regtype_output_omits_type_modifiers() {
    assert_eq!(
        ColumnType::Varchar(Some(7)).regtype_name(),
        "character varying"
    );
    assert_eq!(
        ColumnType::Numeric {
            precision: Some(10),
            scale: Some(2),
        }
        .regtype_name(),
        "numeric"
    );
    assert_eq!(ColumnType::Vector(3).regtype_name(), "vector");
    assert_eq!(
        ColumnType::Array(Box::new(ColumnType::Character(4))).regtype_name(),
        "character[]"
    );
}

#[test]
fn alter_sequence_restart_reads_legacy_and_current_serde_shapes() {
    let omitted: AlterSequence = serde_json::from_str(r#"{"name":"s"}"#).unwrap();
    assert_eq!(omitted.restart, SequenceRestart::Unchanged);
    assert_eq!(omitted.persistence, None);
    assert_eq!(omitted.lifecycle, SequenceLifecycle::Unchanged);

    let legacy_none: AlterSequence =
        serde_json::from_str(r#"{"name":"s","restart":null}"#).unwrap();
    assert_eq!(legacy_none.restart, SequenceRestart::Unchanged);

    let legacy_value: AlterSequence = serde_json::from_str(r#"{"name":"s","restart":7}"#).unwrap();
    assert_eq!(legacy_value.restart, SequenceRestart::With(7));

    let current = AlterSequence {
        name: "s".into(),
        restart: SequenceRestart::FromStart,
        persistence: Some(RelationPersistence::Unlogged),
        lifecycle: SequenceLifecycle::RenameTo {
            name: "renamed".into(),
        },
        ..AlterSequence::default()
    };
    let round_trip: AlterSequence =
        serde_json::from_str(&serde_json::to_string(&current).unwrap()).unwrap();
    assert_eq!(round_trip.restart, SequenceRestart::FromStart);
    assert_eq!(round_trip.persistence, Some(RelationPersistence::Unlogged));
    assert_eq!(
        round_trip.lifecycle,
        SequenceLifecycle::RenameTo {
            name: "renamed".into()
        }
    );
}

#[test]
fn alter_foreign_table_reads_legacy_owners_and_round_trips_current_actions() {
    let legacy: AlterForeignTableStmt =
        serde_json::from_str(r#"{"name":"items","if_exists":true,"owner":"new_owner"}"#).unwrap();
    assert_eq!(
        legacy.action,
        AlterForeignTableAction::OwnerTo("new_owner".into())
    );
    assert_eq!(
        serde_json::to_value(&legacy).unwrap(),
        serde_json::json!({
            "name": "items",
            "if_exists": true,
            "owner": {"kind": "named", "name": "new_owner"}
        })
    );

    let rename = AlterForeignTableStmt {
        name: "items".into(),
        if_exists: false,
        action: AlterForeignTableAction::RenameTo("renamed_items".into()),
    };
    let encoded = serde_json::to_string(&rename).unwrap();
    assert_eq!(
        serde_json::from_str::<AlterForeignTableStmt>(&encoded).unwrap(),
        rename
    );
    assert!(serde_json::from_str::<AlterForeignTableStmt>(
        r#"{"name":"items","if_exists":false,"owner":"role","rename_to":"renamed"}"#,
    )
    .is_err());
}

#[test]
fn function_binding_builtin_identity_is_backward_compatible() {
    let legacy: FunctionBinding =
        serde_json::from_str(r#"{"name":"app.f","argument_types":["text"]}"#).unwrap();
    assert!(!legacy.builtin);

    let declared = crate::catalog::builtin_routines::declaration_oid(
        "pg_catalog.reverse",
        &["text".into()],
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .unwrap()
    .unwrap();
    let builtin = FunctionBinding {
        object_id: None,
        builtin_oid: Some(declared),
        name: "pg_catalog.reverse".into(),
        argument_types: vec!["text".into()],
        builtin: true,
        dispatch: None,
        invocation: None,
        value_binding: None,
        resolution_error: None,
        input_collation: None,
    };
    let encoded = serde_json::to_string(&builtin).unwrap();
    assert!(encoded.contains(r#""builtin":true"#));
    assert_eq!(
        serde_json::from_str::<FunctionBinding>(&encoded).unwrap(),
        builtin
    );
    let old: FunctionBinding = serde_json::from_str(
        r#"{"name":"pg_catalog.reverse","argument_types":["text"],"builtin":true}"#,
    )
    .unwrap();
    assert_eq!(old, builtin);
}

#[test]
fn input_collation_round_trips_as_an_oid_and_legacy_bindings_select_the_default() {
    use crate::catalog::collations::CollationSelection;
    let legacy: FunctionBinding =
        serde_json::from_str(r#"{"name":"lower","argument_types":["text"],"builtin":true}"#)
            .unwrap();
    assert_eq!(legacy.input_collation, None);
    assert_eq!(
        FunctionBinding::selected_input_collation(Some(&legacy)),
        100
    );
    assert_eq!(FunctionBinding::selected_input_collation(None), 100);
    assert!(!serde_json::to_string(&legacy)
        .unwrap()
        .contains("input_collation"));
    for oid in [0, 100, 811, 950, 951, 962, 963, 6411] {
        let mut binding = legacy.clone();
        binding.input_collation = CollationSelection::from_oid(oid);
        let encoded = serde_json::to_value(&binding).unwrap();
        assert_eq!(encoded["input_collation"], serde_json::json!(oid));
        let decoded = serde_json::from_value::<FunctionBinding>(encoded).unwrap();
        assert_eq!(decoded, binding);
        assert_eq!(
            FunctionBinding::selected_input_collation(Some(&decoded)),
            oid
        );
    }
    assert!(serde_json::from_str::<FunctionBinding>(
        r#"{"name":"lower","argument_types":[],"input_collation":1}"#
    )
    .unwrap_err()
    .to_string()
    .starts_with("invalid collation OID 1"));
}

#[test]
fn rebinding_keeps_the_input_collation_analysis_selected() {
    use crate::catalog::collations::CollationSelection;
    let c = CollationSelection::from_oid(950);
    let posix = CollationSelection::from_oid(951);
    let pattern = FunctionBinding::dispatched(FunctionDispatch::Pattern {
        operator: super::PatternOperator::ILike,
        oid: None,
    });
    let mut binding = Some(FunctionBinding::builtin_by_name("ilike", c));
    FunctionBinding::rebind(&mut binding, pattern.clone());
    assert_eq!(binding.as_ref().unwrap().dispatch, pattern.dispatch);
    assert_eq!(binding.unwrap().input_collation, c);
    let mut binding = Some(FunctionBinding::builtin_by_name("lower", c));
    FunctionBinding::rebind(
        &mut binding,
        FunctionBinding::builtin_by_name("lower", posix),
    );
    assert_eq!(binding.unwrap().input_collation, posix);
    let mut binding = None;
    FunctionBinding::rebind(&mut binding, pattern);
    assert_eq!(binding.unwrap().input_collation, None);
}

#[test]
fn conditional_bindings_roundtrip_with_their_operation_and_read_legacy_markers() {
    for name in ["coalesce", "greatest", "least", "nullif"] {
        let binding = FunctionBinding::polymorphic_builtin_syntax(name);
        assert!(binding.is_polymorphic_builtin_syntax());
        let legacy = serde_json::json!({"name": name, "argument_types": [], "builtin": true});
        let restored: FunctionBinding = serde_json::from_value(legacy).unwrap();
        assert_eq!(restored, binding);
        let mut relabeled = binding.clone();
        relabeled.name = "printed label".into();
        let restored: FunctionBinding =
            serde_json::from_value(serde_json::to_value(&relabeled).unwrap()).unwrap();
        assert_eq!(restored, relabeled);
        assert_eq!(
            restored.conditional_expression(),
            binding.conditional_expression()
        );
    }
    for ordinary_name in ["upper", "\"coalesce\"", "ordinary.coalesce"] {
        assert!(!FunctionBinding::is_polymorphic_builtin_syntax_name(
            ordinary_name
        ));
    }
    let fixed = FunctionBinding {
        object_id: None,
        builtin_oid: None,
        name: "coalesce".into(),
        argument_types: vec!["text".into(), "text".into()],
        builtin: true,
        dispatch: None,
        invocation: None,
        value_binding: None,
        resolution_error: None,
        input_collation: None,
    };
    assert!(!fixed.is_polymorphic_builtin_syntax());
}

#[test]
fn legacy_compiler_function_names_upgrade_only_at_the_catalog_boundary() {
    let mut parser_name = "__subscript".to_string();
    let mut parser_binding = None;
    assert!(FunctionBinding::upgrade_legacy_serialized_dispatch(
        &mut parser_name,
        &mut parser_binding
    ));
    assert_eq!(
        parser_binding.and_then(|binding| binding.dispatch),
        Some(FunctionDispatch::Subscript)
    );
    assert_eq!(parser_name, "subscript");

    let mut builtin_name = "__to_hex_int4".to_string();
    let mut builtin_binding = Some(FunctionBinding {
        object_id: None,
        builtin_oid: None,
        name: "pg_catalog.to_hex".into(),
        argument_types: vec!["integer".into()],
        builtin: true,
        dispatch: None,
        invocation: None,
        value_binding: None,
        resolution_error: None,
        input_collation: None,
    });
    assert!(FunctionBinding::upgrade_legacy_serialized_dispatch(
        &mut builtin_name,
        &mut builtin_binding
    ));
    assert_eq!(builtin_name, "pg_catalog.to_hex");
    assert_eq!(
        builtin_binding.and_then(|binding| binding.dispatch),
        Some(FunctionDispatch::ToHexInt4)
    );

    let mut user_name = "__subscript".to_string();
    let user_binding = FunctionBinding {
        object_id: None,
        builtin_oid: None,
        name: "app.__subscript".into(),
        argument_types: vec!["integer".into()],
        builtin: false,
        dispatch: None,
        invocation: None,
        value_binding: None,
        resolution_error: None,
        input_collation: None,
    };
    let mut user_binding_slot = Some(user_binding.clone());
    assert!(!FunctionBinding::upgrade_legacy_serialized_dispatch(
        &mut user_name,
        &mut user_binding_slot
    ));
    assert_eq!(user_name, "__subscript");
    assert_eq!(user_binding_slot, Some(user_binding));

    assert_eq!(
        FunctionDispatch::from_legacy_serialized_name("__range_contained_by_tstzmultirange"),
        Some(FunctionDispatch::Range {
            operation: RangeFunctionOperation::ContainedBy,
            subtype: RangeSubtype::TimestampTz,
            multirange: true,
        })
    );
    assert_eq!(
        FunctionDispatch::from_legacy_serialized_name("app.__subscript"),
        None
    );
}

#[test]
fn routine_invocation_binding_round_trips_and_legacy_bindings_default_to_none() {
    let legacy: FunctionBinding =
        serde_json::from_str(r#"{"name":"app.f","argument_types":["anyelement"]}"#).unwrap();
    assert!(legacy.object_id.is_none());
    assert!(legacy.invocation.is_none());
    assert!(legacy.composite_field().is_none());

    let binding = FunctionBinding {
        object_id: Some([7; 16]),
        builtin_oid: None,
        name: "app.f".into(),
        argument_types: vec!["anyelement".into(), "anyarray".into()],
        builtin: false,
        dispatch: None,
        invocation: Some(Box::new(RoutineInvocationBinding {
            argument_positions: vec![0, 1],
            argument_targets: vec!["integer".into(), "integer[]".into()],
            argument_sources: vec![Some("integer".into()), Some("integer[]".into())],
            parameter_types: vec!["integer".into(), "integer[]".into()],
            return_type: Some("integer".into()),
            variadic_mode: RoutineVariadicMode::Explicit { parameter_index: 1 },
        })),
        value_binding: None,
        resolution_error: None,
        input_collation: None,
    };
    let encoded = serde_json::to_value(&binding).unwrap();
    assert_eq!(
        encoded["invocation"]["variadic_mode"],
        serde_json::json!({ "Explicit": { "parameter_index": 1 } })
    );
    assert_eq!(
        serde_json::from_value::<FunctionBinding>(encoded).unwrap(),
        binding
    );
}

#[test]
fn native_value_bindings_preserve_stored_field_encoding_and_assignment_paths() {
    use super::{AssignmentBinding, AssignmentPathStep, CompositeFieldBinding};
    let field = CompositeFieldBinding {
        type_oid: 42_001,
        number: 2,
        result_type: ColumnType::Integer,
        collation_oid: None,
        dropped: false,
        changed_type: None,
    };
    let mut binding = FunctionBinding::dispatched(FunctionDispatch::FieldSelect);
    binding.set_composite_field(field.clone());
    let encoded = serde_json::to_value(&binding).unwrap();
    assert_eq!(
        encoded["composite_field"],
        serde_json::to_value(field).unwrap()
    );
    assert!(encoded.get("value_binding").is_none());
    assert_eq!(
        serde_json::from_value::<FunctionBinding>(encoded).unwrap(),
        binding
    );
    let null: FunctionBinding =
        serde_json::from_str(r#"{"name":"f","argument_types":[],"composite_field":null}"#).unwrap();
    assert!(null.composite_field().is_none());
    let mut binding = FunctionBinding::dispatched(FunctionDispatch::AssignmentStore);
    binding.set_assignment(AssignmentBinding {
        path: vec![AssignmentPathStep::Field {
            type_oid: 42_001,
            number: 2,
        }],
        value_argument: 1,
    });
    let encoded = serde_json::to_value(&binding).unwrap();
    assert_eq!(encoded["assignment"]["value_argument"], 1);
    assert_eq!(
        serde_json::from_value::<FunctionBinding>(encoded).unwrap(),
        binding
    );
}

#[test]
fn routine_identity_and_call_parameters_are_distinct() {
    let param = |name: &str, mode| FunctionParam {
        name: name.into(),
        type_name: "integer".into(),
        type_reference: None,
        written_type: None,
        mode,
        default: None,
        default_type: None,
    };
    let function = CreateFunction {
        object_id: None,
        catalog_revision: None,
        catalog_oid: None,
        name: "f".into(),
        or_replace: false,
        is_procedure: false,
        params: vec![
            param("input", FunctionParamMode::In),
            param("output", FunctionParamMode::Out),
            param("inout", FunctionParamMode::InOut),
            param("rest", FunctionParamMode::Variadic),
            param("table_column", FunctionParamMode::Table),
        ],
        returns: FunctionReturns::None,
        return_type_reference: None,
        return_written_type: None,
        language: "sql".into(),
        body: FunctionBody::Statements(Vec::new()),
        body_origin: None,
        sql_body_form: Some(crate::ast::SQLBodyForm::Atomic),
        creation_search_path: Vec::new(),
        volatility: FunctionVolatility::Volatile,
        strict: false,
        owner: None,
        security: RoutineSecurityAttributes::default(),
        parallel: FunctionParallel::Unsafe,
        support: None,
        cost: None,
        rows: None,
        config: Vec::new(),
        config_actions: Vec::new(),
        attribute_clauses: crate::ast::RoutineAttributeClauses::default(),
        transform_type_oids: Vec::new(),
        execute_acl: None,
    };

    let identity_names = function
        .identity_params()
        .map(|param| param.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(identity_names, ["input", "inout", "rest"]);
    assert_eq!(function.identity_arity(), 3);
    let function_call_names = function
        .call_params()
        .map(|param| param.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(function_call_names, identity_names);
    assert_eq!(function.call_arity(), 3);
    assert_eq!(function.required_call_arity(), 2);
    assert_eq!(function.signature_arity(), function.call_arity());

    let mut procedure = function.clone();
    procedure.is_procedure = true;
    let procedure_call_names = procedure
        .call_params()
        .map(|param| param.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(procedure_call_names, ["input", "output", "inout", "rest"]);
    assert_eq!(procedure.identity_arity(), 3);
    assert_eq!(procedure.call_arity(), 4);
    assert_eq!(procedure.required_call_arity(), 3);

    let mut legacy = serde_json::to_value(&function).unwrap();
    legacy
        .as_object_mut()
        .unwrap()
        .remove("creation_search_path");
    assert_eq!(
        serde_json::from_value::<CreateFunction>(legacy)
            .unwrap()
            .creation_search_path
            .len(),
        0
    );
    let mut persisted = function;
    persisted.creation_search_path = vec!["app".into(), "public".into()];
    assert_eq!(
        serde_json::from_value::<CreateFunction>(serde_json::to_value(&persisted).unwrap())
            .unwrap()
            .creation_search_path,
        ["app", "public"]
    );
}

#[test]
fn create_table_as_reads_legacy_statements_without_optional_fields() {
    let mut statement = crate::compile("CREATE TABLE copy AS SELECT 1")
        .unwrap()
        .remove(0);
    let Statement::CreateTableAs {
        column_names,
        with_no_data,
        ..
    } = &statement
    else {
        panic!("expected CREATE TABLE AS");
    };
    assert_eq!(column_names.len(), 0);
    assert!(!with_no_data);

    let Statement::CreateTableAs {
        column_names,
        with_no_data,
        ..
    } = &mut statement
    else {
        unreachable!();
    };
    column_names.push("renamed".into());
    *with_no_data = true;
    let mut encoded = serde_json::to_value(statement).unwrap();
    let fields = encoded["CreateTableAs"].as_object_mut().unwrap();
    fields.remove("column_names");
    fields.remove("with_no_data");
    let legacy: Statement = serde_json::from_value(encoded).unwrap();
    let Statement::CreateTableAs {
        column_names,
        with_no_data,
        ..
    } = legacy
    else {
        panic!("expected CREATE TABLE AS");
    };
    assert_eq!(column_names.len(), 0);
    assert!(!with_no_data);
}

#[test]
fn trigger_deferrability_defaults_for_legacy_catalogs_and_round_trips() {
    let Statement::CreateTrigger(ordinary) = crate::compile(
        "CREATE TRIGGER ordinary AFTER INSERT ON items FOR EACH ROW EXECUTE FUNCTION probe()",
    )
    .unwrap()
    .remove(0) else {
        panic!("expected CREATE TRIGGER");
    };
    let mut legacy = serde_json::to_value(&ordinary).unwrap();
    {
        let object = legacy.as_object_mut().unwrap();
        object.remove("constraint");
        object.remove("referenced_table");
        object.remove("deferrability");
    }
    let restored: CreateTrigger = serde_json::from_value(legacy).unwrap();
    assert!(!restored.constraint);
    assert_eq!(restored.referenced_table, None);
    assert_eq!(restored.deferrability, TriggerDeferrability::NotDeferrable);

    let Statement::CreateTrigger(deferred) = crate::compile(
        "CREATE CONSTRAINT TRIGGER deferred AFTER INSERT ON items DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION probe()",
    )
    .unwrap()
    .remove(0)
    else {
        panic!("expected CREATE CONSTRAINT TRIGGER");
    };
    assert_eq!(
        serde_json::from_value::<CreateTrigger>(serde_json::to_value(&deferred).unwrap())
            .unwrap()
            .deferrability,
        TriggerDeferrability::InitiallyDeferred
    );
}

#[test]
fn multidimensional_arrays_expose_one_scalar_or_domain_element_identity() {
    use crate::catalog::type_metadata::{pg_type_element_oid, pg_type_oid};
    let array = ColumnType::from_sql_name("integer[][][]").unwrap();
    assert_eq!(array.array_element_type(), Some(&ColumnType::Integer));
    assert_eq!(
        (pg_type_oid(&array), pg_type_element_oid(&array)),
        (1007, 23)
    );
    let domain = ColumnType::Domain {
        schema: "public".into(),
        name: "numbers".into(),
        oid: 19001,
        array_oid: Some(19002),
        collation_oid: None,
        base: Box::new(array),
    };
    let outer = ColumnType::Array(Box::new(ColumnType::Array(Box::new(domain.clone()))));
    assert_eq!(outer.array_element_type(), Some(&domain));
    assert_eq!(pg_type_element_oid(&outer), 19001);
    assert_eq!(domain.array_element_type(), None);
}

#[test]
fn routine_parameter_readers_borrow_declarations_without_copying_payloads() {
    let Statement::CreateFunction(mut definition) = crate::compile(
        "CREATE FUNCTION inspected(IN x integer, OUT y text, INOUT z bigint, VARIADIC tail integer[]) RETURNS record LANGUAGE sql AS 'SELECT 1'",
    ).unwrap().remove(0) else { panic!("routine definition") };
    let mut table = definition.params[1].clone();
    table.name = "table_column".into();
    table.mode = FunctionParamMode::Table;
    definition.params.push(table);
    for size in [1, 4 * 1024 * 1024] {
        definition.params[0].default = Some(Expr::Literal(uqa_core::Value::Str("x".repeat(size))));
        for procedure in [false, true] {
            definition.is_procedure = procedure;
            let measured = allocation_counter::measure(|| {
                assert_eq!(definition.identity_arity(), 3);
                assert_eq!(definition.output_arity(), 3);
                for (parameter, position) in
                    crate::routines::body_parameters::sql_body_parameters(&definition)
                        .zip([0, 2, 3])
                {
                    assert!(std::ptr::eq(
                        parameter,
                        &raw const definition.params[position]
                    ));
                }
                for (parameter, position) in definition.identity_params().zip([0, 2, 3]) {
                    assert!(std::ptr::eq(
                        parameter,
                        &raw const definition.params[position]
                    ));
                }
                for (parameter, position) in definition.output_params().rev().zip([4, 2, 1]) {
                    assert!(std::ptr::eq(
                        parameter,
                        &raw const definition.params[position]
                    ));
                }
                let positions: &[usize] = if procedure { &[0, 1, 2, 3] } else { &[0, 2, 3] };
                assert_eq!(definition.call_arity(), positions.len());
                for (parameter, position) in definition.call_params().zip(positions) {
                    assert!(std::ptr::eq(
                        parameter,
                        &raw const definition.params[*position]
                    ));
                }
                let mut calls = definition.call_params();
                calls.next();
                assert_eq!(calls.clone().count(), positions.len() - 1);
                assert_eq!(calls.count(), positions.len() - 1);
                let call_positions = if procedure { [1, 3, 4] } else { [1, 2, 3] };
                for (index, (parameter, (position, call_position))) in definition
                    .sql_body_parameters()
                    .zip([0, 2, 3].into_iter().zip(call_positions))
                    .enumerate()
                {
                    assert!(std::ptr::eq(
                        parameter.parameter,
                        &raw const definition.params[position]
                    ));
                    assert_eq!(
                        parameter.name.as_ptr(),
                        definition.params[index].name.as_ptr()
                    );
                    assert_eq!(parameter.call_position, call_position);
                }
                assert_eq!(definition.sql_body_parameters().count(), 3);
                assert_eq!(definition.signature_params().count(), positions.len());
            });
            assert_eq!(measured.count_total, 0, "{size}, {procedure}: {measured:?}");
        }
    }
    definition.params.clear();
    let measured = allocation_counter::measure(|| {
        assert!(definition.identity_params().next().is_none());
        assert!(definition.output_params().next().is_none());
        assert!(definition.call_params().next().is_none());
        assert!(definition.sql_body_parameters().next().is_none());
        assert_eq!(definition.output_arity(), 0);
    });
    assert_eq!(measured.count_total, 0, "{measured:?}");
}
