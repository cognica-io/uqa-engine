//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::{memory::MemoryBudget, CancellationToken};

mod compatibility;
mod retention;

fn compare(text: &str) -> bool {
    let expected = serde_json::from_str::<FunctionBinding>(text);
    let memory = MemoryBudget::new(1 << 24);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    let actual = FunctionBinding::from_stored_json_with_control(text, &control);
    assert_eq!(
        actual.is_ok(),
        expected.is_ok(),
        "{text}: {actual:?} / {expected:?}"
    );
    let valid = expected.is_ok();
    if let (Ok(actual), Ok(expected)) = (actual, expected) {
        assert_eq!(
            serde_json::to_string(&*actual).unwrap(),
            serde_json::to_string(&expected).unwrap(),
            "{text}"
        );
        assert_eq!(memory.used(), actual.reserved_bytes());
    }
    assert_eq!(memory.used(), 0, "{text}");
    valid
}

fn binding(fields: &str) -> String {
    let suffix = if fields.is_empty() {
        String::new()
    } else {
        format!(",{fields}")
    };
    format!(r#"{{"name":"schema.\\\"call","argument_types":["integer","text"]{suffix}}}"#)
}

pub(super) const COMPLETE: &str = r#"{
"object_id":[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,255],
"name":"schema.\"call","argument_types":["integer","text"],"builtin":false,
"dispatch":{"Pattern":{"operator":"Like","oid":1209}},
"invocation":{"argument_positions":[1,0],"argument_targets":["bigint","text"],"argument_sources":["integer",null],"parameter_types":["text","bigint"],"return_type":"text","variadic_mode":{"Expanded":{"parameter_index":1}}},
"composite_field":{"type_oid":40000,"number":-12,"result_type":{"Array":{"Composite":{"schema":"s","name":"original","oid":40001,"array_oid":40002,"relation_oid":50000}}},"collation_oid":100,"dropped":true,"changed_type":{"Domain":{"schema":"s","name":"changed","oid":41000,"array_oid":41001,"collation_oid":100,"base":"Text"}}},
"resolution_error":{"Operator":{"sqlstate":"42883","message":"original error"}},"input_collation":100
}"#;

const ASSIGNMENT: &str = r#""assignment":{"path":[{"Field":{"type_oid":1234,"number":-3}},{"Subscripts":{"first_argument":2,"dimensions":6,"slice":true,"bounds":{"omitted_lower":255,"omitted_upper":192}}}],"value_argument":4}"#;

#[test]
fn stored_call_input_retains_complete_selected_metadata_and_legacy_defaults() {
    assert!(compare(&binding("")));
    assert!(compare(COMPLETE));
    assert!(compare(&binding(ASSIGNMENT)));
    assert!(compare(&binding(r#""output_types":[25,2206,4294967295]"#)));
    for value in ["None", "Expanded", "Explicit"] {
        let variadic = if value == "None" {
            r#""None""#.into()
        } else {
            format!(r#"{{"{value}":{{"parameter_index":0}}}}"#)
        };
        assert!(compare(&binding(&format!(
            r#""invocation":{{"argument_positions":[],"argument_targets":[],"parameter_types":[],"variadic_mode":{variadic}}}"#
        ))));
    }
    for error in [
        r#"{"UndefinedFunction":{"signature":"original(integer)"}}"#,
        r#"{"Operator":["42883","message"]}"#,
        "null",
    ] {
        assert!(compare(&binding(&format!(r#""resolution_error":{error}"#))));
    }
    for oid in [0, 100, 950, 951, u32::MAX] {
        compare(&binding(&format!(r#""input_collation":{oid}"#)));
    }
}

#[test]
fn stored_catalog_bindings_retain_the_selected_oid_and_upgrade_older_signatures() {
    let name = "pg_catalog.pg_get_shmem_allocations";
    let oid = crate::catalog::record_function::CatalogRecord::SharedMemoryAllocations
        .identity()
        .nonzero_oid();
    let legacy = serde_json::json!({"builtin":true, "name":name, "argument_types":[]});
    assert_eq!(
        serde_json::from_value::<FunctionBinding>(legacy.clone())
            .unwrap()
            .builtin_oid,
        Some(oid)
    );
    assert!(compare(&legacy.to_string()));
    for (spelling, expected) in [
        (r#""pg_catalog"."pg_get_shmem_allocations""#, Some(oid)),
        (r#"PG_CATALOG."pg_get_shmem_allocations""#, Some(oid)),
        (r#""PG_CATALOG"."pg_get_shmem_allocations""#, None),
        (r#""pg_catalog"."PG_GET_SHMEM_ALLOCATIONS""#, None),
        (r#""pg_catalog.pg_get_shmem_allocations""#, None),
    ] {
        let mut quoted = legacy.clone();
        quoted["name"] = serde_json::json!(spelling);
        assert!(compare(&quoted.to_string()));
        assert_eq!(
            serde_json::from_value::<FunctionBinding>(quoted)
                .unwrap()
                .builtin_oid,
            expected,
            "{spelling}"
        );
    }
    let mut selected = legacy;
    selected["builtin_oid"] = serde_json::json!(oid);
    selected["name"] = serde_json::json!("a display spelling");
    assert!(compare(&selected.to_string()));
    let retained = serde_json::from_value::<FunctionBinding>(selected.clone()).unwrap();
    assert_eq!(retained.builtin_oid, Some(oid));
    assert_eq!(
        retained.dispatch,
        Some(crate::ast::FunctionDispatch::CatalogRecord(
            crate::catalog::record_function::CatalogRecord::SharedMemoryAllocations,
        ))
    );
    selected["builtin"] = serde_json::json!(false);
    assert!(!compare(&selected.to_string()));
    selected["builtin"] = serde_json::json!(true);
    selected["builtin_oid"] = serde_json::json!(0);
    assert!(!compare(&selected.to_string()));
}

#[test]
fn stored_typed_calls_preserve_their_procedure_or_operator_identity() {
    use crate::{
        ast::{FunctionDispatch, PatternOperator},
        catalog::{builtin_routines::BackendFunction, record_function::CatalogRecord},
    };
    let operation = CatalogRecord::SharedMemoryAllocations;
    let dispatch = FunctionDispatch::CatalogRecord(operation);
    let oid = operation.identity().nonzero_oid();
    let mut binding = FunctionBinding::dispatched(dispatch);
    assert_eq!(binding.builtin_oid, Some(oid));
    binding.name = "display name".into();
    let mut saved = serde_json::to_value(&binding).unwrap();
    saved.as_object_mut().unwrap().remove("builtin_oid");
    assert!(compare(&saved.to_string()));
    assert_eq!(
        serde_json::from_value::<FunctionBinding>(saved.clone()).unwrap(),
        binding
    );

    saved["builtin_oid"] = serde_json::json!(BackendFunction::CurrentPID.entry().oid);
    assert!(!compare(&saved.to_string()));
    saved["dispatch"] = serde_json::json!(FunctionDispatch::NamedArgument);
    assert!(!compare(&saved.to_string()));

    let typed = serde_json::json!({
        "name":"pg_catalog.to_hex", "argument_types":["integer"], "builtin":true,
        "dispatch":FunctionDispatch::ToHexInt4,
    });
    let procedure = crate::catalog::builtin_routines::declaration_oid(
        "pg_catalog.to_hex",
        &["integer".into()],
        &ProductionControl::uncontrolled(),
    )
    .unwrap()
    .unwrap();
    assert!(compare(&typed.to_string()));
    assert_eq!(
        serde_json::from_value::<FunctionBinding>(typed)
            .unwrap()
            .builtin_oid,
        Some(procedure)
    );

    let operator = serde_json::json!({
        "name":"LIKE", "argument_types":["text","text"], "builtin":true,
        "dispatch":FunctionDispatch::Pattern { operator: PatternOperator::Like, oid: None },
    });
    assert!(compare(&operator.to_string()));
    assert_eq!(
        serde_json::from_value::<FunctionBinding>(operator)
            .unwrap()
            .builtin_oid,
        None
    );
}

#[test]
fn stored_call_input_preserves_all_native_dispatch_shapes() {
    for tag in [
        "NamedArgument",
        "VariadicArgument",
        "ArraySubscripts",
        "ArraySlices",
        "Subscript",
        "Slice",
        "FieldSelect",
        "AssignmentStore",
        "AnyOperator",
        "AllOperator",
        "IsDistinct",
        "DistinctNot",
        "RowDistinct",
        "ValueIsDistinct",
        "BetweenSymmetric",
        "ToBinInt4",
        "ToBinInt8",
        "ToHexInt4",
        "ToHexInt8",
        "ToOctInt4",
        "ToOctInt8",
        "RandomInt4Range",
        "RandomInt8Range",
        "RandomNumericRange",
        "RegexSubstring",
        "SimilarSubstring",
        "ArraySortJson",
        "ArrayConcat",
        "ArrayAppend",
        "ArrayPrepend",
        "MergeAction",
    ] {
        assert!(compare(&binding(&format!(r#""dispatch":"{tag}""#))));
        assert!(compare(&binding(&format!(
            r#""dispatch":{{"{tag}":null}}"#
        ))));
    }
    for (tag, payload) in [
        ("NumericOperator", r#""BitXor""#),
        ("BooleanTest", r#""IsNotUnknown""#),
        (
            "ArraySlicesWithBounds",
            r#"{"omitted_lower":255,"omitted_upper":128}"#,
        ),
        ("Pattern", r#"{"operator":"Like","oid":1209}"#),
        ("Pattern", r#"["Like",null]"#),
        ("TextOutput", r#""Format""#),
        ("TextOutput", r#""Concat""#),
        ("TextOutput", r#""ConcatWithSeparator""#),
        ("ObjectPrivilege", r#""Parameter""#),
        ("ObjectPrivilege", r#""LargeObject""#),
        ("PatternEscape", r#"{"similar":true}"#),
        ("ValueNullTest", "[false]"),
        ("Collate", "{}"),
        ("Concat", r#"{"oid":44}"#),
        ("TypeOf", r#"{"type_oid":23}"#),
        (
            "CollationFor",
            r#"{"collation_oid":100,"noncollatable_type_oid":23}"#,
        ),
        ("JsonPath", r#"{"as_text":true,"jsonb":false}"#),
        ("JsonExtract", "[false,true]"),
        (
            "Range",
            r#"{"operation":"ElementContainedBy","subtype":"TimestampTz","multirange":true}"#,
        ),
        ("Enum", r#"{"operation":"First","type_oid":40000}"#),
    ] {
        assert!(compare(&binding(&format!(
            r#""dispatch":{{"{tag}":{payload}}}"#
        ))));
    }
}

#[test]
fn stored_sql_value_calls_keep_operation_and_precision() {
    use crate::ast::SQLValueExpression as F;
    for operation in [
        F::CurrentDate,
        F::CurrentTime(None),
        F::CurrentTime(Some(3)),
        F::CurrentTimestamp(None),
        F::CurrentTimestamp(Some(6)),
        F::LocalTime(None),
        F::LocalTime(Some(1)),
        F::LocalTimestamp(None),
        F::LocalTimestamp(Some(0)),
        F::CurrentRole,
        F::CurrentUser,
        F::User,
        F::SessionUser,
        F::CurrentCatalog,
        F::CurrentSchema,
    ] {
        let (code, modifier) = operation.catalog();
        assert_eq!(F::from_catalog(code, modifier), Some(operation));
        let spelling = serde_json::to_string(&operation).unwrap();
        assert!(compare(&binding(&format!(r#""sql_value":{spelling}"#))));
    }
    let (code, _) = F::CurrentDate.catalog();
    assert!(F::from_catalog(code, 0).is_none());
    let (code, _) = F::LocalTimestamp(Some(0)).catalog();
    assert!(F::from_catalog(code, -1).is_none());
    assert!(F::from_catalog(code, i32::MAX).is_none());
    assert!(F::from_catalog(u8::MAX, -1).is_none());
}
