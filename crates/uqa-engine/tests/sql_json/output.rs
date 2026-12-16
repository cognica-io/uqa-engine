//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{exec, json, s, Engine, Value};

#[test]
fn container_output_uses_outer_line_breaks_and_selected_overloads() {
    let engine = Engine::new();
    for (expression, expected) in [
        (
            "pg_catalog.array_to_json(ARRAY[[1,2],[3,4]],true)",
            json("[[1,2],\n [3,4]]"),
        ),
        ("array_to_json(ARRAY[1,2],'true')", json("[1,\n 2]")),
        (
            "row_to_json(ROW(1,2), true)",
            json("{\"f1\":1,\n \"f2\":2}"),
        ),
        ("array_to_json(ARRAY[1,2], NULL)", Value::Null),
        ("row_to_json(NULL)", Value::Null),
        ("json_build_array()", json("[]")),
    ] {
        let row = exec(&engine, &format!("SELECT {expression} AS j"));
        assert_eq!(row.rows[0]["j"], expected, "{expression}");
    }
    for (expression, expected) in [
        ("array_to_json(1)", "42883"),
        ("row_to_json(1)", "42883"),
        ("row_to_json('x')", "0A000"),
        ("array_to_json('x')", "42804"),
        ("to_json('x')", "42804"),
        ("array_to_json(ARRAY[1], 1)", "42883"),
        ("array_to_json(ARRAY[1], 'invalid')", "22P02"),
    ] {
        let error = engine
            .sql(&format!("SELECT {expression}"), &[])
            .unwrap_err();
        assert_eq!(error.sqlstate(), Some(expected), "{expression}: {error:?}");
    }
    exec(&engine, "CREATE FUNCTION public.array_to_json(integer[]) RETURNS text LANGUAGE sql AS $$ SELECT 'custom'::text $$");
    exec(&engine, "SET search_path = public, pg_catalog");
    for (expression, expected) in [
        ("array_to_json(ARRAY[1,2])", s("custom")),
        ("public.array_to_json(ARRAY[1,2])", s("custom")),
        ("pg_catalog.array_to_json(ARRAY[1,2])", json("[1,2]")),
        ("array_to_json(ARRAY[1,2],false)", json("[1,2]")),
    ] {
        assert_eq!(
            exec(&engine, &format!("SELECT {expression} AS j")).rows[0]["j"],
            expected,
            "{expression}"
        );
    }
}
