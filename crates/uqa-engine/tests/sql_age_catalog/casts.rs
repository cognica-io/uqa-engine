//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! AGE sorts graph numbers by value, while text keys keep their string order.
use super::{exec, scalar, Engine, Value};

fn graph() -> Engine {
    let engine = Engine::new();
    exec(&engine, "SET search_path = ag_catalog, public");
    exec(&engine, "SELECT create_graph('casts')");
    engine
}

#[test]
fn sql_graph_keys_keep_numeric_and_text_identity() {
    let engine = graph();
    let ordered = |items: &str, expression: &str, target: &str| {
        let rows=exec(&engine,&format!("SELECT * FROM cypher('casts',$$ UNWIND {items} AS x RETURN {expression} $$) AS (n {target}) ORDER BY n"));
        rows.rows
            .iter()
            .map(|r| super::text(r.get("n")))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ordered("[-20,-9,-100,4,2222,190,15,1]", "x", "agtype"),
        ["-100", "-20", "-9", "1", "4", "15", "190", "2222"]
    );
    assert_eq!(
        ordered("[true,'9',3,2,[1],{x:0}]", "x", "agtype"),
        [r#"{"x": 0}"#, "[1]", r#""9""#, "true", "2", "3"]
    );
    assert_eq!(
        ordered("['20','1','2','10']", "x", "text"),
        ["1", "10", "2", "20"]
    );
    assert_eq!(
        ordered("['20','1','2','10']", "x::int", "agtype"),
        ["1", "2", "10", "20"]
    );
    assert_eq!(
        ordered("[2,10,0,1]", "x::int4", "agtype"),
        ["0", "1", "2", "10"]
    );
    assert_eq!(
        scalar(
            &engine,
            "SELECT * FROM cypher('casts',$$ RETURN 2.5::integer $$) AS (x bigint)"
        ),
        Value::Int(2)
    );
}

#[test]
fn declared_graph_casts_reach_their_catalog_functions() {
    let engine = graph();
    let rows=exec(&engine,"SELECT castsource::regtype::text AS src, casttarget::regtype::text AS dst, castcontext AS ctx, castmethod AS method, proname AS name FROM pg_cast JOIN pg_proc ON castfunc = pg_proc.oid WHERE castsource IN ('agtype'::regtype,'graphid'::regtype) ORDER BY 1, 2");
    let tuples: Vec<_> = rows
        .rows
        .iter()
        .map(|row| ["src", "dst", "ctx", "method", "name"].map(|k| super::text(row.get(k))))
        .collect();
    assert_eq!(
        tuples,
        [
            ["agtype", "bigint", "a", "f", "agtype_to_int8"],
            ["agtype", "boolean", "i", "f", "agtype_to_bool"],
            ["agtype", "double precision", "e", "f", "agtype_to_float8"],
            ["agtype", "graphid", "i", "f", "agtype_to_graphid"],
            ["agtype", "integer", "e", "f", "agtype_to_int4"],
            ["agtype", "integer[]", "e", "f", "agtype_to_int4_array"],
            ["agtype", "json", "e", "f", "agtype_to_json"],
            ["agtype", "jsonb", "e", "f", "agtype_to_jsonb"],
            ["agtype", "smallint", "e", "f", "agtype_to_int2"],
            ["agtype", "text", "e", "f", "agtype_to_text"],
            ["graphid", "agtype", "e", "f", "graphid_to_agtype"]
        ]
    );
    for (input, expected) in [
        ("ag_catalog.agtype_to_int8('2'::agtype)", Value::Int(2)),
        ("graphid_to_agtype('2'::graphid)", Value::Str("2".into())),
        ("'2'::agtype::bigint", Value::Int(2)),
        ("2::agtype", Value::Str("2".into())),
    ] {
        assert_eq!(
            scalar(&engine, &format!("SELECT {input} AS v")),
            expected,
            "{input}"
        );
    }
}

#[test]
fn labels_select_row_types_before_the_first_match() {
    let engine = graph();
    let sql = "SELECT * FROM cypher('casts', $$MATCH ()-[e:Link]->() RETURN e$$) AS (v edge)";
    super::assert_age_error(
        &engine,
        sql,
        "42846",
        r#"cannot cast type agtype to edge for column "v""#,
    );
    exec(&engine,"SELECT * FROM cypher('casts', $$CREATE (n:Demo)-[e:Link]->(m:Demo) RETURN e$$) AS (v agtype)");
    let result=exec(&engine, "SELECT (v).id AS id, (v).start_id AS src, (v).end_id AS dst, (v).label AS kind, (v).properties AS attributes, v::agtype AS entity FROM cypher('casts', $$MATCH ()-[e:Link]->() RETURN e$$) AS (v edge)");
    let [row] = result.rows.as_slice() else {
        panic!("expected one edge")
    };
    let field = |name: &str| uqa_sql::expr::value_to_string(&row[name]).unwrap();
    assert_eq!(field("id"), "1125899906842625");
    assert_eq!(field("src"), "844424930131969");
    assert_eq!(field("dst"), "844424930131970");
    assert_eq!(field("kind"), r#""Link""#);
    assert_eq!(field("attributes"), "{}");
    assert_eq!(
        row["entity"],
        scalar(
            &engine,
            "SELECT * FROM cypher('casts', $$MATCH ()-[e:Link]->() RETURN e$$) AS (v agtype)"
        )
    );
    assert_eq!(
        scalar(&engine, "SELECT 'ag_catalog.vertex'::regclass::text"),
        Value::Str("vertex".into())
    );
}

#[test]
fn graph_comparisons_follow_visible_signatures() {
    let engine = graph();
    let query = |sql: &str, expected: &[bool]| {
        let row = exec(&engine, sql);
        let [row] = row.rows.as_slice() else {
            panic!("expected a single comparison row")
        };
        assert_eq!(row.len(), expected.len());
        for (index, &value) in expected.iter().enumerate() {
            assert_eq!(row[&format!("v{index}")], Value::Bool(value), "{sql}");
        }
    };
    query("SELECT '9'::agtype < '11'::agtype AS v0,9::integer < '11'::agtype AS v1,agtype_any_lt('9'::agtype,11) AS v2,agtype_any_lt(9::int2,'11'::agtype) AS v3",&[true;4]);
    exec(&engine,"CREATE FUNCTION public.ignore_graph(agtype,agtype) RETURNS boolean LANGUAGE SQL IMMUTABLE AS 'SELECT false'");
    exec(&engine,"CREATE OPERATOR public.< (LEFTARG = agtype, RIGHTARG = agtype, FUNCTION = public.ignore_graph)");
    query(
        "SELECT '9'::agtype < '11'::agtype AS v0,'9'::agtype OPERATOR(public.<) '11'::agtype AS v1",
        &[true, false],
    );
    exec(&engine, "SET search_path=public,ag_catalog");
    query("SELECT '9'::agtype < '11'::agtype AS v0,'9'::agtype OPERATOR(ag_catalog.<) '11'::agtype AS v1,2 < '9'::agtype AS v2",&[false,true,true]);
    query(
        r#"SELECT ROW('2'::graphid,'"a"'::agtype,'{}'::agtype)::vertex = ROW('2'::graphid,'"b"'::agtype,'{}'::agtype)::vertex AS v0"#,
        &[true],
    );
    exec(&engine, "SET search_path=public");
    query(
        "SELECT '9'::ag_catalog.agtype OPERATOR(ag_catalog.<) '11'::ag_catalog.agtype AS v0",
        &[true],
    );
}

#[test]
fn graph_id_joins_resolve_equality_in_the_operator_search_path() {
    let engine = graph();
    exec(
        &engine,
        "SELECT * FROM cypher('casts', $$ CREATE (a:Src)-[:Link]->(b:Dst) $$) AS (v agtype)",
    );
    let join = |op: &str| {
        engine.sql(
            &format!(
                r#"SELECT r.id::text AS id FROM casts."Link" r
            JOIN casts."Src" a ON r.start_id {op} a.id
            JOIN casts."Dst" b ON r.end_id {op} b.id"#
            ),
            &[],
        )
    };
    let expected = join("=").unwrap().rows;
    assert_eq!(expected.len(), 1);
    exec(&engine, "RESET search_path");
    assert_eq!(join("=").unwrap_err().sqlstate(), Some("42883"));
    assert_eq!(join("OPERATOR(ag_catalog.=)").unwrap().rows, expected);
    exec(&engine, "SET search_path=public,ag_catalog");
    assert_eq!(join("=").unwrap().rows, expected);
}

#[test]
fn stored_graph_rows_compare_by_entity_id() {
    let engine = graph();
    for (ty, pair) in [
        (
            "vertex",
            r#"ROW('2'::graphid,'"a"'::agtype,'{}'::agtype)::vertex,ROW('2'::graphid,'"b"'::agtype,'{}'::agtype)::vertex"#,
        ),
        (
            "edge",
            r#"ROW('2'::graphid,'"a"'::agtype,'3'::graphid,'4'::graphid,'{}'::agtype)::edge,ROW('2'::graphid,'"b"'::agtype,'4'::graphid,'3'::graphid,'{}'::agtype)::edge"#,
        ),
    ] {
        exec(
            &engine,
            &format!("CREATE TABLE public.test_{ty}(a {ty},b {ty})"),
        );
        exec(
            &engine,
            &format!("INSERT INTO public.test_{ty} VALUES ({pair})"),
        );
        assert_eq!(
            scalar(&engine, &format!("SELECT a=b FROM public.test_{ty}")),
            Value::Bool(true)
        );
        assert_eq!(
            scalar(&engine, &format!("SELECT a<>b FROM public.test_{ty}")),
            Value::Bool(false)
        );
    }
}

#[test]
fn graph_and_sql_numeric_inputs_keep_the_declared_float_width() {
    let engine = graph();
    for (input, expected, native) in [
        ("'1.1'::agtype + 0.1::real", "1.2", "1.2::numeric"),
        (
            "'0'::agtype + 1.2345678::real",
            "1.2345678",
            "1.2345678::numeric",
        ),
        (
            "1.2345678::real + '0'::agtype",
            "1.2345678",
            "1.2345678::numeric",
        ),
        ("'0'::agtype + 1.2345678::float8", "1.2345678", "1.2345678"),
        (
            "'0::numeric'::agtype + 1.2345678901234567::float8",
            "1.23456789012346",
            "1.23456789012346::numeric",
        ),
        ("'0.0'::agtype + 'NaN'::real", "0.0NaN", "\"0.0NaN\""),
        (
            "'1.0'::agtype + '-Infinity'::real",
            "1.0-Infinity",
            "\"1.0-Infinity\"",
        ),
        ("1.2345678::real::numeric", "1.23457", "1.23457"),
        (
            "1.2345678901234567::double precision::numeric",
            "1.23456789012346",
            "1.23456789012346",
        ),
    ] {
        let sql = format!("SELECT ({input})::text AS value, ({input}) AS native");
        let result = exec(&engine, &sql);
        let [row] = result.rows.as_slice() else {
            panic!("single scalar output for {sql}")
        };
        assert_eq!(super::text(row.get("value")), expected, "{sql}");
        let rendered = match row.get("native") {
            Some(Value::Str(s)) => s.clone(),
            Some(Value::Decimal(n)) => n.to_sql_string(),
            value => panic!("unexpected result {value:?} for {sql}"),
        };
        assert_eq!(rendered, native, "{sql}");
    }
}

#[test]
fn graph_catalog_rows_and_arrays_resolve_in_the_extension_namespace() {
    let engine = graph();
    for relation in [
        "ag_graph",
        "ag_label",
        "pg_class",
        "pg_type",
        "pg_namespace",
    ] {
        let query = format!("SELECT pg_typeof(x)::text AS name FROM {relation} x LIMIT 1");
        assert_eq!(scalar(&engine, &query), Value::Str(relation.into()));
        let ids=format!("SELECT reltype='{relation}'::regtype AND t.typarray='{relation}[]'::regtype AND t.typrelid=c.oid FROM pg_class c JOIN pg_type t ON t.oid=c.reltype WHERE c.oid='{relation}'::regclass");
        assert_eq!(scalar(&engine, &ids), Value::Bool(true));
    }
    for relation in ["ag_graph", "ag_label"] {
        let hidden = format!("SELECT to_regtype('pg_catalog.{relation}')");
        assert_eq!(scalar(&engine, &hidden), Value::Null);
    }
}

#[rstest::rstest]
#[case::signatures(include_str!("../../../../tests/parity/pg18/age_management.expected.json"))]
#[case::evaluation(include_str!("../../../../tests/parity/pg18/age_option_evaluation.expected.json"))]
fn management_procedures_match_apache_age(
    #[case] reference: &str,
    #[values(0, 1, 2, 3)] provider: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("management"));
    crate::pg18_oracle::verify(&engine, reference);
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn entity_casts_and_procedures_match_apache_age(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("entity_casts"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/age_entity_casts.expected.json"),
    );
}
