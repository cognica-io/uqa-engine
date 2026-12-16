//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Names, overloads and callbacks from an installed host type, compared with `PostgreSQL` 18.4.

use super::*;

#[test]
fn qualified_and_prefix_operators_select_the_declared_argument_and_callback() {
    let db = database();
    run(&db, "CREATE SCHEMA op");
    run(&db,"CREATE FUNCTION op.add_parts(rational,rational) RETURNS int LANGUAGE SQL AS $$SELECT split_part($1::text,'/',1)::int + split_part($2::text,'/',1)::int$$");
    run(
        &db,
        "CREATE FUNCTION op.add_parts(integer,integer) RETURNS int LANGUAGE SQL AS $$SELECT 0$$",
    );
    let create="CREATE OPERATOR op.+# (LEFTARG=rational,RIGHTARG=rational, FUNCTION=op.add_parts, COMMUTATOR=OPERATOR(op.+#))";
    let query = "SELECT '2/3'::rational +# '1/4'::rational AS v";
    run(&db, create);
    check(
        &db,
        "SELECT '2/3'::rational OPERATOR(op.+#) '1/4'::rational AS v",
        &Value::Int(3),
    );
    fail(&db, query, "42883");
    run(&db, "SET search_path=op,public");
    check(&db, "SELECT '2/3'::rational +# '1/4' AS v", &Value::Int(3));
    check(&db,"SELECT oprcom=oid AND oprleft='rational'::regtype AND oprright=oprleft AND oprresult='integer'::regtype AND oprcode='op.add_parts(rational,rational)'::regprocedure AS v FROM pg_operator WHERE oprnamespace='op'::regnamespace",&Value::Bool(true));
    fail(&db, create, "42723");
    run(&db,"CREATE FUNCTION op.num(rational) RETURNS int LANGUAGE SQL AS $$SELECT split_part($1::text,'/',1)::int$$");
    run(
        &db,
        "CREATE OPERATOR op.!! (RIGHTARG=rational, PROCEDURE=op.num)",
    );
    check(&db, "SELECT !! '9/2'::rational AS v", &Value::Int(9));
    fail(
        &db,
        "CREATE OPERATOR op.## (LEFTARG=rational, FUNCTION=op.num)",
        "42P13",
    );
    run(
        &db,
        "ALTER FUNCTION op.add_parts(rational,rational) RENAME TO sum_parts",
    );
    check(&db, query, &Value::Int(3));
    fail(
        &db,
        "DROP FUNCTION op.sum_parts(rational,rational)",
        "2BP01",
    );
    run(&db, "DROP OPERATOR op.+#(rational,rational)");
    run(&db, "DROP OPERATOR op.!!(NONE,rational)");
    run(&db, "DROP FUNCTION op.sum_parts(rational,rational)");
    db.close().unwrap();
}

#[test]
fn a_mixed_signature_competes_with_builtin_arithmetic() {
    let db = database();
    run(&db,"CREATE FUNCTION plusone(rational,integer) RETURNS int LANGUAGE SQL AS $$ SELECT split_part($1::text,'/',1)::int + $2 $$");
    run(
        &db,
        "CREATE OPERATOR + (leftarg=rational,rightarg=integer, function=plusone)",
    );
    check(&db, "SELECT '9/6'::rational + 5 AS v", &Value::Int(8));
    check(
        &db,
        "SELECT '9/6'::rational OPERATOR(public.+) '5' AS v",
        &Value::Int(8),
    );
    check(&db, "SELECT 3+4 AS v", &Value::Int(7));
    fail(&db, "SELECT 5+'9/6'::rational", "42883");
    db.close().unwrap();
}

/// The reference package uses its native `PostgreSQL` I/O functions and
/// the same SQL comparator. Stored frame order differs from fraction order.
#[test]
fn declared_rational_order_controls_unique_keys_and_clustering() {
    let db = database();
    run(&db, include_str!("../../../postgresql/order.sql"));
    run(&db, "CREATE TABLE fractions (v rational)");
    run(
        &db,
        "INSERT INTO fractions VALUES ('1/2'), ('10/11'), ('-3/2'), (NULL), ('1/3')",
    );
    run(&db, "CREATE UNIQUE INDEX fractions_value ON fractions(v)");
    fail(&db, "INSERT INTO fractions VALUES ('-2/-4')", "23505");
    run(
        &db,
        "INSERT INTO fractions VALUES ('9/27') ON CONFLICT(v rational_ops) DO NOTHING",
    );
    run(
        &db,
        "UPDATE fractions SET v='3/2' WHERE v = '10/11'::rational",
    );
    run(&db, "CLUSTER fractions USING fractions_value");
    check(
        &db,
        "SELECT pg_get_indexdef('fractions_value'::regclass) AS v",
        &Value::Str(
            "CREATE UNIQUE INDEX fractions_value ON public.fractions USING btree (v)".into(),
        ),
    );
    let result = db
        .sql(
            "SELECT v::text AS printed FROM fractions ORDER BY ctid",
            &[],
        )
        .unwrap();
    assert_eq!(
        result
            .rows
            .iter()
            .map(|row| row["printed"].clone())
            .collect::<Vec<_>>(),
        vec![
            Value::Str("-3/2".into()),
            Value::Str("1/3".into()),
            Value::Str("1/2".into()),
            Value::Str("3/2".into()),
            Value::Null
        ]
    );
    db.close().unwrap();
}

fn samples() -> uqa_engine::Engine {
    let db = database();
    run(&db, include_str!("../../../postgresql/order.sql"));
    run(&db, "CREATE TABLE samples (v rational); INSERT INTO samples VALUES ('1/2'), ('1/3'), ('-3/2'), ('5/10'), (NULL), ('10/11');");
    db
}

#[test]
fn ordered_scans_and_unique_results_use_the_declared_class() {
    let db = samples();
    printed(
        &db,
        "SELECT v::text AS printed FROM samples ORDER BY samples.v",
        &[
            Value::Str("-3/2".into()),
            Value::Str("1/3".into()),
            Value::Str("1/2".into()),
            Value::Str("1/2".into()),
            Value::Str("10/11".into()),
            Value::Null,
        ],
    );
    printed(
        &db,
        "SELECT v::text AS printed FROM samples ORDER BY samples.v DESC LIMIT 4",
        &[
            Value::Null,
            Value::Str("10/11".into()),
            Value::Str("1/2".into()),
            Value::Str("1/2".into()),
        ],
    );
    printed(
        &db,
        "SELECT v::text AS printed FROM (SELECT DISTINCT v FROM samples) s ORDER BY s.v",
        &[
            Value::Str("-3/2".into()),
            Value::Str("1/3".into()),
            Value::Str("1/2".into()),
            Value::Str("10/11".into()),
            Value::Null,
        ],
    );
    db.close().unwrap();
}

#[test]
fn group_keys_and_set_operations_use_the_declared_class() {
    let db = samples();
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples GROUP BY v ORDER BY v",
        &[
            Value::Int(1),
            Value::Int(1),
            Value::Int(2),
            Value::Int(1),
            Value::Int(1),
        ],
    );
    printed(
        &db,
        "SELECT count(DISTINCT v) AS printed FROM samples",
        &[Value::Int(4)],
    );
    printed(
        &db,
        "SELECT count(*) AS printed FROM (SELECT v FROM samples UNION SELECT v FROM samples) s",
        &[Value::Int(5)],
    );
    db.close().unwrap();
}

#[test]
fn join_operators_use_the_declared_class() {
    let db = samples();
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples a JOIN samples b USING (v)",
        &[Value::Int(7)],
    );
    db.close().unwrap();
}

#[test]
fn membership_operators_use_the_declared_class() {
    let db = samples();
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v IN ('1/2'::rational, '10/11'::rational)",
        &[Value::Int(3)],
    );
    db.close().unwrap();
}

#[test]
fn nested_field_operators_use_the_declared_class() {
    let db = samples();
    printed(
        &db,
        "SELECT ARRAY['1/3'::rational] < ARRAY['1/2'::rational] AS printed",
        &[Value::Bool(true)],
    );
    printed(
        &db,
        "SELECT ARRAY['1/3'::rational] = ARRAY['1/2'::rational] AS printed",
        &[Value::Bool(false)],
    );
    printed(
        &db,
        "SELECT row('1/3'::rational,1) < row('1/2'::rational,0) AS printed",
        &[Value::Bool(true)],
    );
    db.close().unwrap();
}
fn printed(db: &uqa_engine::Engine, sql: &str, expected: &[Value]) {
    let result = db
        .sql(sql, &[])
        .unwrap_or_else(|error| panic!("{sql} {error:?}"));
    assert_eq!(result.rows.len(), expected.len(), "{sql}");
    for (row, value) in result.rows.iter().zip(expected) {
        assert_eq!(&row["printed"], value, "{sql}");
    }
}

#[test]
fn ascending_and_descending_search_members_are_independent() {
    let db = samples();
    run(&db, "DROP OPERATOR CLASS rational_ops USING btree");
    run(&db, "CREATE OPERATOR CLASS partial_order DEFAULT FOR TYPE rational USING btree AS OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, FUNCTION 1 rational_cmp(rational,rational)");
    printed(
        &db,
        "SELECT v::text AS printed FROM samples ORDER BY samples.v LIMIT 1",
        &[Value::Str("-3/2".into())],
    );
    for query in [
        "SELECT v FROM samples ORDER BY v DESC",
        "SELECT row_number() OVER (ORDER BY v DESC) FROM samples",
        "SELECT v FROM samples UNION ALL SELECT v FROM samples ORDER BY v DESC",
    ] {
        fail(&db, query, "42883");
    }
    db.close().unwrap();
}

fn shadowed_equality() -> uqa_engine::Engine {
    let db = samples();
    run(&db, "CREATE SCHEMA alternate;");
    run(&db, "CREATE FUNCTION alternate.relation(a rational,b rational) RETURNS boolean LANGUAGE SQL IMMUTABLE STRICT AS $$SELECT rational_cmp(a,b) <> 0$$;");
    run(&db, "CREATE OPERATOR alternate.= (LEFTARG=rational, RIGHTARG=rational, FUNCTION=alternate.relation);");
    run(&db, "SET search_path=alternate,public;");
    db
}

#[test]
fn using_predicates_respect_the_selected_equality_overload() {
    let db = shadowed_equality();
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples a JOIN samples b USING(v)",
        &[Value::Int(18)],
    );
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples a JOIN samples b ON a.v OPERATOR(public.=) b.v",
        &[Value::Int(7)],
    );
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples a NATURAL JOIN samples b",
        &[Value::Int(18)],
    );
    run(&db, "RESET search_path;");
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples a JOIN samples b USING(v)",
        &[Value::Int(7)],
    );
    db.close().unwrap();
}

#[test]
fn array_comparisons_follow_the_bound_overload_and_qualification() {
    let db = shadowed_equality();
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v IN ('1/2'::rational,'10/11'::rational)",
        &[Value::Int(5)],
    );
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v = ANY(ARRAY['1/2'::rational])",
        &[Value::Int(3)],
    );
    printed(&db, "SELECT count(*) AS printed FROM samples WHERE v = ALL(ARRAY['1/2'::rational, '10/11'::rational])", &[Value::Int(2)]);
    printed(&db, "SELECT count(*) AS printed FROM samples WHERE v OPERATOR(public.=) ANY(ARRAY['1/2'::rational])", &[Value::Int(2)]);
    run(&db, "RESET search_path;");
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v IN ('1/2'::rational,'10/11'::rational)",
        &[Value::Int(3)],
    );
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v = ANY(ARRAY['1/2'::rational])",
        &[Value::Int(2)],
    );
    printed(&db, "SELECT count(*) AS printed FROM samples WHERE v = ALL(ARRAY['1/2'::rational, '10/11'::rational])", &[Value::Int(0)]);
    printed(&db, "SELECT count(*) AS printed FROM samples WHERE v OPERATOR(public.=) ANY(ARRAY['1/2'::rational])", &[Value::Int(2)]);

    db.close().unwrap();
}

#[test]
fn declared_array_operators_retain_nulls_and_require_boolean_results() {
    let db = shadowed_equality();
    run(&db, "CREATE OPERATOR alternate.<> (LEFTARG=rational, RIGHTARG=rational, FUNCTION=alternate.relation);");
    run(&db, "CREATE OPERATOR alternate.@= (LEFTARG=rational, RIGHTARG=rational, FUNCTION=alternate.relation);");
    run(&db, "CREATE OPERATOR alternate.@# (LEFTARG=rational, RIGHTARG=rational, FUNCTION=rational_cmp);");
    printed(&db,"SELECT count(*) AS printed FROM samples WHERE v NOT IN ('1/2'::rational, '10/11'::rational)",&[Value::Int(2)]);
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v @= ANY(ARRAY['1/2'::rational])",
        &[Value::Int(3)],
    );
    printed(
        &db,
        "SELECT '1/2'::rational = ANY(ARRAY[NULL, '1/2'::rational]) AS printed",
        &[Value::Null],
    );
    printed(
        &db,
        "SELECT '1/2'::rational = ANY(ARRAY[NULL, '1/3'::rational]) AS printed",
        &[Value::Bool(true)],
    );
    fail(
        &db,
        "SELECT '1/2'::rational @# ANY(ARRAY['1/3'::rational])",
        "42809",
    );
    db.close().unwrap();
}

#[test]
fn array_operator_identity_survives_a_change_to_the_view_search_path() {
    let db = shadowed_equality();
    run(
        &db,
        "CREATE VIEW public.chosen AS SELECT v FROM samples WHERE v = ANY(ARRAY['1/2'::rational]);",
    );
    run(&db, "RESET search_path;");
    printed(
        &db,
        "SELECT count(*) AS printed FROM chosen",
        &[Value::Int(3)],
    );
    let view = db
        .sql(
            "SELECT pg_get_viewdef('chosen'::regclass) AS definition",
            &[],
        )
        .unwrap();
    let Value::Str(text) = &view.rows[0]["definition"] else {
        panic!("expected view definition");
    };
    assert!(text.contains("OPERATOR(alternate.=) ANY"), "{text}");
    fail(
        &db,
        "DROP OPERATOR alternate.= (rational, rational)",
        "2BP01",
    );
    db.close().unwrap();
}

#[test]
fn external_order_keeps_the_representative_of_each_rational_group() {
    let db = samples();
    run(&db, "CREATE TABLE wide (v rational, padding text)");
    run(&db,"INSERT INTO wide SELECT v, repeat(n::text, 1792) FROM samples CROSS JOIN generate_series(1,8) numbers(n)");
    let last = Value::Str("8".repeat(1792));
    for memory in ["64kB", "64MB"] {
        run(&db, &format!("SET work_mem TO '{memory}'"));
        let result = db.sql("SELECT DISTINCT ON (v) v::text AS printed, padding FROM wide ORDER BY v, padding DESC",&[]).unwrap();
        let expected = [Some("-3/2"), Some("1/3"), Some("1/2"), Some("10/11"), None];
        assert_eq!(result.rows.len(), expected.len());
        for (row, expected) in result.rows.iter().zip(expected) {
            assert_eq!(
                row["printed"],
                expected.map_or(Value::Null, |text| Value::Str(text.into()))
            );
            assert_eq!(row["padding"], last);
        }
        printed(
            &db,
            "SELECT count(*) AS printed FROM wide GROUP BY v ORDER BY v",
            &[
                Value::Int(8),
                Value::Int(8),
                Value::Int(16),
                Value::Int(8),
                Value::Int(8),
            ],
        );
    }
    db.close().unwrap();
}

#[test]
fn single_list_value_observes_the_operator_search_path() {
    let db = shadowed_equality();
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v IN ('1/2'::rational)",
        &[Value::Int(3)],
    );
    run(&db, "RESET search_path");
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v IN ('1/2'::rational)",
        &[Value::Int(2)],
    );
    db.close().unwrap();
}

#[test]
fn current_row_membership_observes_the_operator_search_path() {
    let db = shadowed_equality();
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v IN (v)",
        &[Value::Int(0)],
    );
    run(&db, "RESET search_path");
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v IN (v)",
        &[Value::Int(5)],
    );
    db.close().unwrap();
}

#[test]
fn mixed_list_observes_the_operator_search_path() {
    let db = shadowed_equality();
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v IN (v,'1/2'::rational)",
        &[Value::Int(3)],
    );
    run(&db, "RESET search_path");
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v IN (v,'1/2'::rational)",
        &[Value::Int(5)],
    );
    db.close().unwrap();
}

#[test]
fn array_and_column_observes_the_operator_search_path() {
    let db = shadowed_equality();
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v IN (v,'1/2'::rational,'10/11'::rational)",
        &[Value::Int(5)],
    );
    run(&db, "RESET search_path");
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v IN (v,'1/2'::rational,'10/11'::rational)",
        &[Value::Int(5)],
    );
    db.close().unwrap();
}

#[test]
fn distinct_predicate_observes_the_operator_search_path() {
    let db = shadowed_equality();
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v IS DISTINCT FROM v",
        &[Value::Int(5)],
    );
    run(&db, "RESET search_path");
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v IS DISTINCT FROM v",
        &[Value::Int(0)],
    );
    db.close().unwrap();
}

#[test]
fn nullif_observes_the_operator_search_path() {
    let db = shadowed_equality();
    printed(
        &db,
        "SELECT count(NULLIF(v,v)) AS printed FROM samples",
        &[Value::Int(5)],
    );
    run(&db, "RESET search_path");
    printed(
        &db,
        "SELECT count(NULLIF(v,v)) AS printed FROM samples",
        &[Value::Int(0)],
    );
    db.close().unwrap();
}

#[test]
fn quantified_subquery_observes_the_operator_search_path() {
    let db = shadowed_equality();
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v = ANY(SELECT v FROM samples)",
        &[Value::Int(5)],
    );
    run(&db, "RESET search_path");
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE v = ANY(SELECT v FROM samples)",
        &[Value::Int(5)],
    );
    db.close().unwrap();
}

#[test]
fn row_equality_observes_the_operator_search_path() {
    let db = shadowed_equality();
    fail(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE ROW(v,v) = ROW(v,v)",
        "0A000",
    );
    run(&db, "RESET search_path");
    printed(
        &db,
        "SELECT count(*) AS printed FROM samples WHERE ROW(v,v) = ROW(v,v)",
        &[Value::Int(5)],
    );
    db.close().unwrap();
}

#[test]
fn comparison_syntax_requires_a_boolean_operator_result() {
    let db = samples();
    run(&db,"CREATE SCHEMA alternate; CREATE OPERATOR alternate.= (LEFTARG=rational, RIGHTARG=rational, FUNCTION=rational_cmp); SET search_path=alternate,public;");
    for (statement, state) in [
        (
            "SELECT '1/2'::rational IS DISTINCT FROM '1/3'::rational",
            "42804",
        ),
        ("SELECT NULLIF('1/2'::rational,'1/3'::rational)", "42804"),
        (
            "SELECT '1/2'::rational = ANY (SELECT '1/3'::rational)",
            "42804",
        ),
        (
            "SELECT '1/2'::rational IN ('1/3'::rational,'3/4'::rational)",
            "42809",
        ),
        ("SELECT '1/2'::rational IN ('1/3'::rational)", "42804"),
        (
            "SELECT count(*) FROM samples WHERE v IN (v,'1/2'::rational)",
            "42804",
        ),
    ] {
        fail(&db, statement, state);
    }
    db.close().unwrap();
}
