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
