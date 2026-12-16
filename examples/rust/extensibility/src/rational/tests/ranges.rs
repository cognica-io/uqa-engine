//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

fn ordered() -> uqa_engine::Engine {
    let db = database();
    run(&db, include_str!("../../../postgresql/order.sql"));
    db
}

fn spans() -> uqa_engine::Engine {
    let db = ordered();
    run(&db, "CREATE SCHEMA measurements;\
        CREATE FUNCTION measurements.descending(a rational,b rational) RETURNS integer LANGUAGE SQL IMMUTABLE STRICT AS $$SELECT public.rational_cmp(b,a)$$;\
        CREATE OPERATOR CLASS measurements.rational_ops FOR TYPE rational USING btree AS OPERATOR 1 >, OPERATOR 2 >=, OPERATOR 3 =, OPERATOR 4 <=, OPERATOR 5 <, FUNCTION 1 measurements.descending(rational,rational);\
        CREATE TYPE fraction_span AS RANGE (SUBTYPE=rational, multirange_type_name=fraction_spans);\
        CREATE TYPE countdown AS RANGE (SUBTYPE=rational, subtype_opclass=measurements.rational_ops, multirange_type_name=countdowns);\
        CREATE TABLE slopes (n integer, x countdown);\
        INSERT INTO slopes VALUES (1, countdown('3/4','1/4')),(2, countdown('1/2','1/3')), (3,'empty'),(4,NULL),(5,'[6/8,2/8)');\
        ALTER OPERATOR CLASS measurements.rational_ops USING btree RENAME TO reverse_order;");
    db
}

#[test]
fn default_and_qualified_classes_select_independent_orders() {
    let db = spans();
    check(
        &db,
        "SELECT fraction_span('1/2','2/3')::text AS v",
        &Value::Str("[1/2,2/3)".into()),
    );
    check(
        &db,
        "SELECT countdown('3/4','1/4')::text AS v",
        &Value::Str("[3/4,1/4)".into()),
    );
    check(&db, "SELECT opcname AS v FROM pg_range r JOIN pg_opclass oc ON r.rngsubopc=oc.oid WHERE r.rngtypid='countdown'::regtype", &Value::Str("reverse_order".into()));
    fail(
        &db,
        "DROP OPERATOR CLASS measurements.reverse_order USING btree",
        "2BP01",
    );
    fail(&db, "SELECT countdown('1/4','3/4')", "22000");
}

#[test]
fn declared_comparison_governs_containment_and_coalescing() {
    let db = spans();
    check(
        &db,
        "SELECT count(*) AS v FROM slopes WHERE x @> '1/2'::rational",
        &Value::Int(3),
    );
    check(
        &db,
        "SELECT count(*) AS v FROM slopes WHERE x = countdown('3/4','1/4')",
        &Value::Int(2),
    );
    check(
        &db,
        "SELECT countdowns(countdown('1/2','1/3'),countdown('3/4','1/2'))::text AS v",
        &Value::Str("{[3/4,1/3)}".into()),
    );
}

#[test]
fn distinct_and_grouping_use_the_selected_range_order() {
    let db = spans();
    printed(
        &db,
        "SELECT x::text AS printed FROM slopes ORDER BY slopes.x,n",
        &[
            Value::Str("empty".into()),
            Value::Str("[3/4,1/4)".into()),
            Value::Str("[3/4,1/4)".into()),
            Value::Str("[1/2,1/3)".into()),
            Value::Null,
        ],
    );
    check(
        &db,
        "SELECT count(*) AS v FROM (SELECT DISTINCT x FROM slopes) d",
        &Value::Int(4),
    );
    printed(
        &db,
        "SELECT count(*) AS printed FROM slopes GROUP BY x ORDER BY x",
        &[Value::Int(1), Value::Int(2), Value::Int(1), Value::Int(1)],
    );
}

#[test]
fn unique_index_compares_bounds_through_the_selected_class() {
    let db = spans();
    fail(&db, "CREATE UNIQUE INDEX slopes_x ON slopes(x)", "23505");
    run(
        &db,
        "DELETE FROM slopes WHERE n=5; CREATE UNIQUE INDEX slopes_x ON slopes(x)",
    );
    fail(&db, "INSERT INTO slopes VALUES (6,'[6/8,2/8)')", "23505");
}

#[test]
fn subtype_selection_rejects_unknown_and_incompatible_classes() {
    let db = database();
    fail(
        &db,
        "CREATE TYPE plain_span AS RANGE(SUBTYPE=rational)",
        "42704",
    );
    fail(
        &db,
        "CREATE TYPE wrong_span AS RANGE(SUBTYPE=rational,SUBTYPE_OPCLASS=pg_catalog.int4_ops)",
        "42804",
    );
    fail(
        &db,
        "CREATE TYPE no_class_span AS RANGE(SUBTYPE=rational,SUBTYPE_OPCLASS=absent_ops)",
        "42704",
    );
}

#[test]
fn missing_comparison_is_reported_when_the_range_is_used() {
    let db = ordered();
    run(&db, "CREATE OPERATOR CLASS incomplete FOR TYPE rational USING btree AS OPERATOR 3 =; CREATE TYPE missing_span AS RANGE(SUBTYPE=rational,SUBTYPE_OPCLASS=incomplete)");
    fail(&db, "SELECT missing_span('1/4','3/4')", "XX000");
}

#[test]
fn a_projected_text_label_orders_the_output_not_the_source_range() {
    let db = spans();
    printed(
        &db,
        "SELECT x::text AS printed FROM slopes ORDER BY printed,n",
        &[
            Value::Str("[1/2,1/3)".into()),
            Value::Str("[3/4,1/4)".into()),
            Value::Str("[3/4,1/4)".into()),
            Value::Str("empty".into()),
            Value::Null,
        ],
    );
}

#[test]
fn range_operations_keep_physical_values_through_a_view() {
    let db = spans();
    run(&db,"CREATE VIEW bounds AS SELECT n,lower(x) AS first,upper(x) AS last, isempty(x) AS vacant FROM slopes");
    printed(
        &db,
        "SELECT first::text AS printed FROM bounds ORDER BY n",
        &[
            Value::Str("3/4".into()),
            Value::Str("1/2".into()),
            Value::Null,
            Value::Null,
            Value::Str("3/4".into()),
        ],
    );
    printed(
        &db,
        "SELECT vacant AS printed FROM bounds ORDER BY n",
        &[
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(true),
            Value::Null,
            Value::Bool(false),
        ],
    );
}

#[test]
fn both_directions_accept_only_the_bound_range_family() {
    let db = spans();
    for predicate in [
        "x @> '1/2'::rational",
        "'1/2'::rational <@ x",
        "x && countdown('1/2','1/3')",
        "x @> countdown('1/2','1/3')",
    ] {
        printed(
            &db,
            &format!("SELECT {predicate} AS printed FROM slopes ORDER BY n"),
            &[
                Value::Bool(true),
                Value::Bool(true),
                Value::Bool(false),
                Value::Null,
                Value::Bool(true),
            ],
        );
    }
    fail(
        &db,
        "SELECT x && fraction_span('1/2','3/4') FROM slopes",
        "42883",
    );
    fail(&db, "SELECT x @> 1 FROM slopes", "42883");
}

#[test]
fn multirange_predicates_share_the_selected_subtype() {
    let db = spans();
    for expr in [
        "countdowns(countdown('3/4','1/4')) @> '1/2'::rational",
        "countdown('3/4','1/4') && countdowns(countdown('1/2','1/3'))",
        "countdown('3/4','1/4') @> '[1/2,1/3)'",
        "countdown('3/4','1/4') -|- countdown('1/4','1/5')",
    ] {
        check(&db, &format!("SELECT {expr} AS v"), &Value::Bool(true));
    }
    check(
        &db,
        "SELECT lower(countdowns(countdown('3/4','1/4')))::text AS v",
        &Value::Str("3/4".into()),
    );
}

#[test]
fn positions_compare_the_selected_family_outer_endpoints() {
    let db = spans();
    check(
        &db,
        "SELECT countdown('3/4','1/4') << countdown('1/4','1/5') AS v",
        &Value::Bool(true),
    );
}

#[test]
fn range_arithmetic_uses_the_enclosing_bound_order() {
    let db = spans();
    check(
        &db,
        "SELECT (countdown('3/4','1/4') + countdown('1/4','1/5'))::text AS v",
        &Value::Str("[3/4,1/5)".into()),
    );
}

#[test]
fn merging_two_ranges_preserves_their_selected_type() {
    let db = spans();
    check(
        &db,
        "SELECT range_merge(countdown('3/4','1/2'),countdown('1/3','1/4'))::text AS v",
        &Value::Str("[3/4,1/4)".into()),
    );
}

#[test]
fn converting_to_a_multirange_keeps_the_generated_type() {
    let db = spans();
    check(
        &db,
        "SELECT multirange(countdown('3/4','1/2'))::text AS v",
        &Value::Str("{[3/4,1/2)}".into()),
    );
}

#[test]
fn two_cardinalities_share_the_declared_subtype_for_position_and_containment() {
    let db = spans();
    for predicate in [
        "countdown('3/4','1/4') OPERATOR(pg_catalog.<<) countdowns(countdown('1/4','1/5'))",
        "countdowns(countdown('3/4','1/4')) >> countdown('4/4','3/4')",
        "countdown('3/4','1/4') &< countdowns(countdown('1/2','1/5'))",
        "countdown('3/4','1/4') <@ countdowns(countdown('3/4','1/5'))",
        "countdowns(countdown('3/4','1/5')) @> countdown('3/4','1/4')",
        "countdowns(countdown('3/4','1/4')) << '[1/4,1/5)'::countdown",
    ] {
        check(&db, &format!("SELECT {predicate} AS v"), &Value::Bool(true));
    }
    for expr in [
        "countdown('3/4','1/4') << fraction_span('1/4','3/4')",
        "countdown('3/4','1/4') && fraction_spans(fraction_span('1/4','3/4'))",
    ] {
        fail(&db, &format!("SELECT {expr}"), "42883");
    }
}

#[test]
fn range_overloads_reject_wrong_arity_and_cardinality() {
    let db = spans();
    for expr in [
        "lower(x,x)",
        "isempty(x,x)",
        "multirange(countdowns())",
        "range_merge(x)",
    ] {
        fail(&db, &format!("SELECT {expr} FROM slopes"), "42883");
    }
}

#[test]
fn covering_a_multirange_preserves_emptiness_and_bounds() {
    let db = spans();
    check(
        &db,
        "SELECT range_merge(countdowns(countdown('3/4','1/2'),countdown('1/3','1/4')))::text AS v",
        &Value::Str("[3/4,1/4)".into()),
    );
    check(
        &db,
        "SELECT range_merge(countdowns())::text AS v",
        &Value::Str("empty".into()),
    );
}

#[test]
fn a_concrete_overload_can_shadow_an_accessor() {
    let db = spans();
    run(&db,"CREATE FUNCTION measurements.lower(countdown) RETURNS text LANGUAGE SQL IMMUTABLE AS $$SELECT 'custom'::text$$;SET search_path=measurements,pg_catalog,public");
    check(
        &db,
        "SELECT lower(x)::text AS v FROM slopes WHERE n=1",
        &Value::Str("custom".into()),
    );
    check(
        &db,
        "SELECT pg_catalog.lower(x)::text AS v FROM slopes WHERE n=1",
        &Value::Str("3/4".into()),
    );
}

#[test]
fn polymorphic_routines_keep_the_range_and_its_endpoint() {
    let db = spans();
    run(&db,"CREATE FUNCTION extract_head(anyrange) RETURNS anyelement LANGUAGE SQL IMMUTABLE AS $$ SELECT lower($1) $$; CREATE FUNCTION same_span(anyrange) RETURNS anyrange LANGUAGE SQL IMMUTABLE AS $$ SELECT $1 $$");
    check(
        &db,
        "SELECT extract_head(x)::text AS v FROM slopes WHERE n=1",
        &Value::Str("3/4".into()),
    );
    check(
        &db,
        "SELECT same_span(x)::text AS v FROM slopes WHERE n=1",
        &Value::Str("[3/4,1/4)".into()),
    );
}

#[test]
fn domain_input_and_renames_preserve_the_original_constructor() {
    let db = spans();
    run(&db,"CREATE DOMAIN fractional AS countdown;CREATE VIEW bounds AS SELECT n,lower(x) AS first,upper(x) AS last, isempty(x) AS vacant FROM slopes");
    check(
        &db,
        "SELECT lower(x::fractional)::text AS v FROM slopes WHERE n=1",
        &Value::Str("3/4".into()),
    );
    run(&db, "ALTER TYPE countdown RENAME TO decreasing");
    check(
        &db,
        "SELECT first::text AS v FROM bounds WHERE n=1",
        &Value::Str("3/4".into()),
    );
    check(
        &db,
        "SELECT countdown('1/2','1/4')::text AS v",
        &Value::Str("[1/2,1/4)".into()),
    );
    fail(&db, "SELECT decreasing('1/2','1/4')::text", "42883");
}

#[test]
fn comparison_only_endpoint_joins_preserve_all_duplicate_pairs() {
    let db = spans();
    check(
        &db,
        "SELECT count(*) AS v FROM slopes a JOIN slopes b ON a.x=b.x",
        &Value::Int(6),
    );
}

#[test]
fn comparison_only_aggregate_distinct_uses_the_selected_order() {
    let db = spans();
    check(
        &db,
        "SELECT count(DISTINCT x) AS v FROM slopes",
        &Value::Int(3),
    );
    check(
        &db,
        "SELECT count(DISTINCT ARRAY[x]) AS v FROM slopes",
        &Value::Int(4),
    );
    check(
        &db,
        "SELECT (array_agg(x ORDER BY x))[2]::text AS v FROM slopes",
        &Value::Str("[3/4,1/4)".into()),
    );
}

#[test]
fn default_parameters_use_the_same_polymorphic_range_identity() {
    let db = spans();
    for (parameter, result, body, argument, expected) in [
        ("anyrange", "anyelement", "lower($1)", "x", "3/4"),
        (
            "anymultirange",
            "anyrange",
            "range_merge($1)",
            "multirange(x)",
            "[3/4,1/4)",
        ),
        (
            "anycompatiblerange",
            "anycompatible",
            "lower($1)",
            "x",
            "3/4",
        ),
        (
            "anycompatiblemultirange",
            "anycompatiblerange",
            "range_merge($1)",
            "multirange(x)",
            "[3/4,1/4)",
        ),
    ] {
        let name = format!("inspect_{parameter}");
        run(&db,&format!("CREATE FUNCTION {name}({parameter}, a integer DEFAULT 4) RETURNS {result} LANGUAGE SQL IMMUTABLE AS $$ SELECT {body} $$"));
        for inputs in [argument.to_owned(), format!("{argument},4")] {
            check(
                &db,
                &format!("SELECT {name}({inputs})::text AS v FROM slopes WHERE n=1"),
                &Value::Str(expected.into()),
            );
        }
    }
}

#[test]
fn a_shared_endpoint_does_not_unify_independent_range_declarations() {
    let db = spans();
    run(&db,"CREATE FUNCTION shared_decl(anyrange,anyrange) RETURNS boolean LANGUAGE SQL IMMUTABLE AS $$SELECT $1=$2$$");
    fail(
        &db,
        "SELECT shared_decl(x,fraction_span('1/4','3/4')) FROM slopes WHERE n=1",
        "42883",
    );
    check(
        &db,
        "SELECT shared_decl(x,countdown('3/4','1/4')) AS v FROM slopes WHERE n=1",
        &Value::Bool(true),
    );
}

#[test]
fn declared_positions_in_an_operator_subquery_retain_both_types() {
    let db = spans();
    run(&db,"CREATE VIEW earlier AS SELECT n, x OPERATOR(pg_catalog.<<) ANY (SELECT countdowns(countdown('1/4','1/5'))) AS v FROM slopes");
    printed(
        &db,
        "SELECT v AS printed FROM earlier ORDER BY n",
        &[
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(false),
            Value::Null,
            Value::Bool(true),
        ],
    );
}

#[test]
fn mixed_range_constraints_preserve_their_operator_in_both_directions() {
    let db = spans();
    run(&db,"CREATE TABLE gates (r countdown, m countdowns, CONSTRAINT only_overlap CHECK (r && m), CONSTRAINT inverse CHECK (m && r))");
    run(
        &db,
        "INSERT INTO gates SELECT x,multirange(x) FROM slopes WHERE n=1",
    );
    for (name, expression) in [("inverse", "(m && r)"), ("only_overlap", "(r && m)")] {
        check(&db,&format!("SELECT pg_get_expr(conbin,conrelid) AS v FROM pg_constraint WHERE conname='{name}'"),&Value::Str(expression.into()));
    }
    fail(&db, "INSERT INTO gates VALUES ('[6/8,2/8)','{}')", "23514");
}

#[test]
fn retained_accessors_survive_concrete_overload_creation_and_rename() {
    let db = spans();
    run(
        &db,
        "CREATE VIEW previous_limits AS SELECT n,lower(x) AS l,upper(x) AS u FROM slopes",
    );
    run(&db,"CREATE FUNCTION public.lower(countdown) RETURNS text LANGUAGE SQL IMMUTABLE AS $$ SELECT 'custom'::text $$; CREATE FUNCTION public.upper(countdown) RETURNS text LANGUAGE SQL IMMUTABLE AS $$ SELECT 'top'::text $$");
    for (call, expected) in [
        ("lower(x)", "custom"),
        ("upper(x)", "top"),
        ("pg_catalog.lower(x)", "3/4"),
        ("pg_catalog.upper(x)", "1/4"),
    ] {
        check(
            &db,
            &format!("SELECT {call}::text AS v FROM slopes WHERE n=1"),
            &Value::Str(expected.into()),
        );
    }
    run(&db,"CREATE VIEW new_limits AS SELECT n,lower(x) AS l,upper(x) AS u FROM slopes;ALTER FUNCTION public.upper(countdown) RENAME TO top");
    for (source, call, expected) in [
        ("previous_limits", "l", "3/4"),
        ("previous_limits", "u", "1/4"),
        ("new_limits", "l", "custom"),
        ("new_limits", "u", "top"),
        ("slopes", "upper(x)", "1/4"),
        ("slopes", "top(x)", "top"),
    ] {
        check(
            &db,
            &format!("SELECT {call}::text AS v FROM {source} WHERE n=1"),
            &Value::Str(expected.into()),
        );
    }
}
