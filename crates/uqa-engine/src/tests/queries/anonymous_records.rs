//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::Engine;
use uqa_core::{memory::ProductionControl, Value};
use uqa_sql::expr::composites::TupleType;

/// `PostgreSQL` 18.4 exposes the assigned modifier in the header of the anonymous row returned by a `BEFORE` trigger. Each case starts in its own connection.
#[rstest::rstest]
#[case::fresh("SELECT 1", 0)]
#[case::matching("SELECT ROW(0::integer, ''::text)", 0)]
#[case::repeated("SELECT ROW(1), ROW(2), ROW(NULL::integer)", 1)]
#[case::three(
    "SELECT ROW(1), ROW('prior'::text,2::bigint,3::real), ROW(4::bigint,5)",
    3
)]
#[case::types(
    "SELECT ROW(1::numeric(8,2)), ROW(2::numeric(12,2)), ROW(3::numeric(8,2))",
    2
)]
#[case::collations(
    r#"SELECT ROW('x'::text COLLATE "C"), ROW('y'::text COLLATE "POSIX")"#,
    2
)]
#[case::empty("SELECT ROW(), ROW()", 1)]
#[case::constant_nested("SELECT ROW(ROW(1::bigint))", 2)]
#[case::inner_folded_first("SELECT ROW(ROW(0::integer, ''::text))", 0)]
#[case::outer_initialized_first("SELECT ROW(ROW(id, txt)) FROM entries", 1)]
#[case::aliased("SELECT r FROM (SELECT 1::integer AS id, ''::text AS txt) r", 1)]
#[case::matching_field_names("SELECT r FROM (SELECT id AS f1, txt AS f2 FROM entries) r", 0)]
#[case::unused_constructor("SELECT ROW(id::bigint) FROM entries LIMIT 0", 1)]
#[case::empty_scan("SELECT ROW(id::bigint) FROM entries WHERE false", 1)]
#[case::folded_arm("SELECT CASE WHEN false THEN ROW(id::bigint) END FROM entries", 0)]
#[case::conditional_arm("SELECT CASE WHEN id<0 THEN ROW(id::bigint) END FROM entries", 1)]
#[case::prepared("PREPARE pending AS SELECT ROW(id::bigint) FROM entries", 0)]
#[case::executed(
    "PREPARE pending AS SELECT ROW(id::bigint) FROM entries; EXECUTE pending",
    1
)]
#[case::rollback(
    "SAVEPOINT prior; SELECT ROW(1::bigint); ROLLBACK TO prior; RELEASE prior",
    1
)]
#[case::whole_row_projection("SELECT r FROM (SELECT id AS a, txt AS b FROM entries) r LIMIT 0", 1)]
#[case::whole_row_scan("SELECT r FROM (SELECT id AS a, txt AS b FROM entries OFFSET 0) r", 1)]
#[case::whole_row_limit(
    "SELECT r FROM (SELECT id AS a, txt AS b FROM entries OFFSET 0) r LIMIT 0",
    0
)]
#[case::whole_row_filter(
    "SELECT r FROM (SELECT id AS a, txt AS b FROM entries OFFSET 0) r WHERE false",
    0
)]
#[case::grouped_whole_row(
    "SELECT r FROM (SELECT id, max(txt) AS b FROM entries GROUP BY id) r LIMIT 0",
    0
)]
#[case::nominal("SELECT entries FROM entries", 0)]
#[case::projected_field(
    "SELECT (r).a FROM (SELECT id AS a, txt AS b FROM entries) r LIMIT 0",
    0
)]
#[case::shadowing_column("SELECT r FROM (SELECT id AS r, txt AS b FROM entries) r LIMIT 0", 0)]
#[case::projected_argument("SELECT row_to_json(r) FROM (SELECT id,txt FROM entries) r LIMIT 0", 1)]
#[case::volatile_target("SELECT r FROM (SELECT id, random() AS a FROM entries) r LIMIT 0", 0)]
#[case::volatile_predicate(
    "SELECT r FROM (SELECT id,txt FROM entries WHERE random()<1) r LIMIT 0",
    1
)]
#[case::distinct_input("SELECT r FROM (SELECT DISTINCT id,txt FROM entries) r LIMIT 0", 0)]
#[case::ordered_input("SELECT r FROM (SELECT id,txt FROM entries ORDER BY id) r LIMIT 0", 0)]
#[case::source_free("SELECT r FROM (SELECT 42 AS a) r LIMIT 0", 1)]
#[case::single_values("SELECT r FROM (VALUES (1,'a')) r(a,b) LIMIT 0", 1)]
#[case::nullable_input(
    "SELECT r FROM entries s LEFT JOIN (SELECT id,txt FROM entries) r ON r.id=s.id LIMIT 0",
    1
)]
#[case::enclosing_range("SELECT (SELECT r) FROM (SELECT id,txt FROM entries) r LIMIT 0", 1)]
#[case::folded_cte("WITH r AS (SELECT id,txt FROM entries) SELECT r FROM r LIMIT 0", 1)]
#[case::materialized_cte(
    "WITH r AS MATERIALIZED (SELECT id,txt FROM entries) SELECT r FROM r LIMIT 0",
    0
)]
fn sql_rows_register_the_postgresql_descriptor_in_this_session(
    #[case] sql: &str,
    #[case] expected: i32,
) {
    let engine = Engine::new();
    engine.sql("CREATE TABLE entries(id integer, txt text); INSERT INTO entries VALUES (7, 'x'); BEGIN", &[]).unwrap();
    engine.sql(sql, &[]).unwrap();
    let result = engine.sql("SELECT ROW(0::integer, ''::text)", &[]).unwrap();
    let Some(Value::Row(row)) = result.value_at(0, 0) else {
        panic!("missing record")
    };
    let record =
        TupleType::from_row(row, Some(&engine), &ProductionControl::uncontrolled()).unwrap();
    assert_eq!(record.modifier, expected, "{sql}");
    engine.sql("ROLLBACK", &[]).unwrap();
}
