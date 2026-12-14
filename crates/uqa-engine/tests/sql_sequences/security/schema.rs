//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn column_types_follow_declaration_order_and_expand_serial_only_for_new_columns(
    #[case] provider: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("columns"));
    db.sql(
        "CREATE SCHEMA declarations;
         SET search_path = declarations, pg_catalog;
         CREATE TABLE existing(a integer);
         INSERT INTO existing VALUES (1);
         CREATE FUNCTION matrix_rows() RETURNS record LANGUAGE SQL AS $$ SELECT ARRAY[[1,2],[3,4]] $$;
         CREATE TYPE carrier AS (a integer)",
        &[],
    )
    .unwrap();
    for (sql, state) in [
        (
            "SELECT * FROM matrix_rows() AS t(a pg_catalog.pg_node_tree[], b numeric(0))",
            "42704",
        ),
        (
            "SELECT * FROM ROWS FROM (matrix_rows() AS (a pg_node_tree[], b numeric(0))) AS t",
            "42704",
        ),
        (
            "SELECT * FROM matrix_rows() AS t(a integer[], b numeric(0))",
            "22023",
        ),
        (
            "SELECT * FROM ROWS FROM (matrix_rows() AS (a integer[], b numeric(0))) AS t",
            "22023",
        ),
        (
            "CREATE TYPE sample AS (x pg_catalog.interval('32767', '3', '4'))",
            "22023",
        ),
        (
            "CREATE TYPE sample AS (x pg_catalog.varchar('10485761'))",
            "22023",
        ),
        ("CREATE TYPE sample AS (x bpchar('10485761'))", "22023"),
        ("SELECT NULL::bpchar('bad')", "22P02"),
        ("SELECT NULL::bpchar(1,2)", "22023"),
        ("CREATE TABLE t(a pg_node_tree[], b numeric(0))", "42704"),
        ("CREATE TABLE t(a numeric(0), b pg_node_tree[])", "22023"),
        ("CREATE TABLE t(a absent_type, b varchar(0))", "42704"),
        ("CREATE TABLE t(a absent_type, b numeric(2,-1001))", "42704"),
        ("CREATE TABLE t(a absent_type, b numeric(1+1))", "42704"),
        ("CREATE TABLE t(a absent_type, b serial(2))", "42704"),
        ("CREATE TABLE t(a absent_type(1+2))", "42704"),
        ("CREATE TABLE t(a numeric(0,1+2))", "42601"),
        ("CREATE TABLE t(a numeric('bad',1+2))", "42601"),
        ("CREATE TABLE t(a numeric(bad_precision))", "22P02"),
        ("CREATE TABLE t(a numeric(0,'a'))", "22P02"),
        ("CREATE TABLE t(a numeric(2.4))", "22P02"),
        ("CREATE TABLE t(a numeric(2147483648))", "22003"),
        ("CREATE TABLE t(a numeric(null))", "42601"),
        ("ALTER TABLE existing ADD COLUMN b numeric($1)", "42601"),
        (
            "ALTER TABLE existing ALTER COLUMN a TYPE numeric('bad')",
            "22P02",
        ),
        ("CREATE TYPE pair AS (a absent_type, b numeric(0))", "42704"),
        ("ALTER TYPE carrier ALTER ATTRIBUTE a TYPE serial", "42704"),
    ] {
        assert_eq!(sqlstate(&db, sql), state, "{sql}");
    }
    db.sql(
        "CREATE TYPE limits AS (span pg_catalog.interval('32767','3'), v pg_catalog.varchar('10485760'), c bpchar('10485760'));
         CREATE TABLE prices(a numeric('3', '1')); INSERT INTO prices VALUES (12.34)",
        &[],
    )
    .unwrap();
    assert_eq!(
        scalar(&db, "SELECT a::text AS v FROM prices"),
        Value::Str("12.3".into())
    );
    assert_eq!(
        scalar(&db, "SELECT 12.34::numeric('3','1')::text AS v"),
        Value::Str("12.3".into())
    );
    for target in ["bpchar('3')", "pg_catalog.bpchar('3')", "bpchar('0x3')"] {
        let sql = format!("SELECT octet_length('x'::{target})::text AS v");
        assert_eq!(scalar(&db, &sql), Value::Str("3".into()), "{sql}");
    }
    check_dimensioned_type_resolution(&db);
    for name in [
        "smallserial",
        "serial2",
        "serial",
        "serial4",
        "bigserial",
        "serial8",
        "serial[]",
        "serial(2)",
    ] {
        let sql = format!("ALTER TABLE existing ALTER COLUMN a TYPE {name}");
        assert_eq!(sqlstate(&db, &sql), "42704", "{sql}");
    }
    for sql in [
        "CREATE TABLE t(a serial(2))",
        "ALTER TABLE existing ADD COLUMN b serial(2)",
    ] {
        let error = db.sql(sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42601"));
        assert_eq!(
            error.to_string(),
            r#"type modifier is not allowed for type "integer""#
        );
    }
    db.sql(
        "CREATE DOMAIN declarations.pg_node_tree AS integer;
         CREATE DOMAIN declarations.serial AS integer CHECK (VALUE > 0);
         ALTER TABLE existing ALTER COLUMN a TYPE serial;
         ALTER TABLE existing ADD COLUMN b serial",
        &[],
    )
    .unwrap();
    assert_eq!(
        sqlstate(&db, "CREATE TABLE t(a pg_node_tree[], b numeric(0))"),
        "22023"
    );
    assert_eq!(
        scalar(&db, "SELECT pg_typeof(a)::text AS v FROM existing"),
        Value::Str("serial".into())
    );
    assert_eq!(
        scalar(&db, "SELECT pg_typeof(b)::text AS v FROM existing"),
        Value::Str("integer".into())
    );
    assert_eq!(scalar(&db, "SELECT b AS v FROM existing"), Value::Int(1));
    assert_eq!(
        sqlstate(&db, "INSERT INTO existing(a) VALUES (-1)"),
        "23514"
    );
}

fn check_dimensioned_type_resolution(db: &Engine) {
    db.sql(
        "CREATE TABLE shapes (a vector(2), b tensor(3), c vector(4)[]);
         SELECT NULL::vector(3), NULL::tensor(4);
         CREATE DOMAIN declarations.vector AS text;
         CREATE DOMAIN declarations.tensor AS int;
         CREATE TABLE selected_shapes (a vector, b tensor, c pg_catalog.vector(3), d pg_catalog.tensor(2))",
        &[],
    ).unwrap();
    for declaration in ["vector(3)", "tensor(2)", "declarations.vector(1)[]"] {
        let sql = format!("CREATE TABLE invalid_shape(a {declaration})");
        assert_eq!(sqlstate(db, &sql), "42601", "{sql}");
    }
}

fn create_schema_security_roles(engine: &Engine) {
    for sql in [
        "CREATE ROLE schema_acl_owner",
        "CREATE ROLE schema_sequence_owner",
        "CREATE ROLE schema_sequence_new_owner",
        "CREATE ROLE schema_sequence_outsider",
        "GRANT CREATE ON DATABASE uqa TO schema_acl_owner",
        "SET ROLE schema_acl_owner",
        "CREATE SCHEMA sequence_source",
        "CREATE SCHEMA sequence_target",
        "RESET ROLE",
        "REVOKE CREATE ON DATABASE uqa FROM schema_acl_owner",
    ] {
        engine
            .sql(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn sequence_options_and_namespace_errors_follow_creation_order(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    engine
        .sql(
            "CREATE ROLE sequence_guest;
             CREATE SCHEMA restricted;
             CREATE SEQUENCE restricted.existing START 41;
             SET ROLE sequence_guest",
            &[],
        )
        .unwrap();
    for (target, namespace_error) in [
        ("restricted.fresh", "42501"),
        ("restricted.existing", "42501"),
        ("absent_schema.fresh", "3F000"),
    ] {
        for (options, ordinary_error) in [
            ("INCREMENT 0", "22023"),
            ("AS absent_type", "42704"),
            ("AS text", "22023"),
            ("", namespace_error),
        ] {
            let ordinary = format!("CREATE SEQUENCE {target} {options}");
            let conditional = format!("CREATE SEQUENCE IF NOT EXISTS {target} {options}");
            assert_eq!(sqlstate(&engine, &ordinary), ordinary_error, "{ordinary}");
            assert_eq!(
                sqlstate(&engine, &conditional),
                namespace_error,
                "{conditional}"
            );
        }
    }
    engine.sql("RESET ROLE", &[]).unwrap();
    assert_eq!(
        sqlstate(
            &engine,
            "CREATE SEQUENCE restricted.existing AS absent_type"
        ),
        "42704"
    );
    engine
        .sql(
            "CREATE SEQUENCE IF NOT EXISTS restricted.existing AS absent_type",
            &[],
        )
        .unwrap();
    assert_eq!(
        engine
            .create_sequence("restricted.existing", 10, 0, false)
            .unwrap_err(),
        "INCREMENT must not be zero"
    );
    assert!(!engine
        .create_sequence("restricted.existing", 10, 0, true)
        .unwrap());
    assert!(engine
        .create_sequence("restricted.fresh", 10, 0, true)
        .is_err());
    assert_eq!(
        scalar(&engine, "SELECT nextval('restricted.existing') AS v"),
        Value::Int(41)
    );
    engine.sql("CREATE SEQUENCE restricted.fresh", &[]).unwrap();
}

#[test]
fn sequence_schema_privileges_cover_create_and_access() {
    let engine = Engine::new();
    create_schema_security_roles(&engine);
    verify_schema_create_privilege(&engine);
    verify_sequence_schema_usage(&engine);
    assert_eq!(
        scalar(
            &engine,
            "SELECT nspacl::text AS v FROM pg_catalog.pg_namespace WHERE nspname = 'sequence_source'",
        ),
        Value::Str("{schema_acl_owner=UC/schema_acl_owner,schema_sequence_owner=UC/schema_acl_owner,schema_sequence_outsider=U/schema_acl_owner}".into())
    );
}

fn verify_schema_create_privilege(engine: &Engine) {
    engine.sql("SET ROLE schema_sequence_owner", &[]).unwrap();
    assert_eq!(
        sqlstate(engine, "CREATE SEQUENCE sequence_source.ids"),
        "42501"
    );
    assert_eq!(
        scalar(
            engine,
            "SELECT count(*) AS v FROM information_schema.schemata WHERE schema_name = 'sequence_source'",
        ),
        Value::Int(0)
    );
    assert_eq!(
        sqlstate(
            engine,
            "CREATE SEQUENCE sequence_source.invalid_ids INCREMENT 0",
        ),
        "22023"
    );
    engine.sql("RESET ROLE", &[]).unwrap();

    engine
        .sql(
            "GRANT CREATE ON SCHEMA sequence_source TO schema_sequence_owner",
            &[],
        )
        .unwrap();
    engine.sql("SET ROLE schema_sequence_owner", &[]).unwrap();
    engine
        .sql("CREATE SEQUENCE sequence_source.ids", &[])
        .unwrap();
    assert_eq!(
        scalar(
            engine,
            "SELECT schema_owner AS v FROM information_schema.schemata WHERE schema_name = 'sequence_source'",
        ),
        Value::Str("schema_acl_owner".into())
    );
    engine.sql("RESET ROLE", &[]).unwrap();
    engine
        .sql(
            "REVOKE CREATE ON SCHEMA sequence_source FROM schema_sequence_owner",
            &[],
        )
        .unwrap();
    engine.sql("SET ROLE schema_sequence_owner", &[]).unwrap();
    assert_eq!(
        sqlstate(
            engine,
            "CREATE SEQUENCE IF NOT EXISTS sequence_source.ids",
        ),
        "42501",
        "CREATE permission is checked before IF NOT EXISTS collision handling only after it is revoked",
    );
    engine.sql("RESET ROLE", &[]).unwrap();
}

fn verify_sequence_schema_usage(engine: &Engine) {
    engine
        .sql(
            "GRANT USAGE, CREATE ON SCHEMA sequence_source TO schema_sequence_owner",
            &[],
        )
        .unwrap();
    engine.sql("SET ROLE schema_sequence_owner", &[]).unwrap();
    engine
        .sql(
            "GRANT USAGE, SELECT, UPDATE ON SEQUENCE sequence_source.ids TO schema_sequence_outsider",
            &[],
        )
        .unwrap();
    engine.sql("RESET ROLE", &[]).unwrap();

    engine
        .sql("SET ROLE schema_sequence_outsider", &[])
        .unwrap();
    assert_eq!(
        sqlstate(engine, "SELECT nextval('sequence_source.ids')"),
        "42501"
    );
    assert_eq!(
        sqlstate(engine, "SELECT * FROM sequence_source.ids"),
        "42501"
    );
    engine.sql("RESET ROLE", &[]).unwrap();
    engine
        .sql(
            "GRANT USAGE ON SCHEMA sequence_source TO schema_sequence_outsider",
            &[],
        )
        .unwrap();
    engine
        .sql("SET ROLE schema_sequence_outsider", &[])
        .unwrap();
    assert_eq!(
        scalar(engine, "SELECT nextval('sequence_source.ids') AS v"),
        Value::Int(1)
    );
    assert_eq!(
        scalar(engine, "SELECT last_value AS v FROM sequence_source.ids"),
        Value::Int(1)
    );
    engine.sql("RESET ROLE", &[]).unwrap();
}

#[test]
fn sequence_schema_privileges_cover_owner_and_namespace_changes() {
    let engine = Engine::new();
    create_schema_security_roles(&engine);
    for sql in [
        "GRANT USAGE, CREATE ON SCHEMA sequence_source TO schema_sequence_owner",
        "SET ROLE schema_sequence_owner",
        "CREATE SEQUENCE sequence_source.ids",
        "RESET ROLE",
    ] {
        engine
            .sql(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    engine
        .sql(
            "GRANT schema_sequence_new_owner TO schema_sequence_owner WITH INHERIT FALSE, SET TRUE",
            &[],
        )
        .unwrap();
    engine.sql("SET ROLE schema_sequence_owner", &[]).unwrap();
    assert_eq!(
        sqlstate(
            &engine,
            "ALTER SEQUENCE sequence_source.ids OWNER TO schema_sequence_new_owner",
        ),
        "42501"
    );
    engine.sql("RESET ROLE", &[]).unwrap();
    engine
        .sql(
            "GRANT CREATE ON SCHEMA sequence_source TO schema_sequence_new_owner",
            &[],
        )
        .unwrap();
    engine.sql("SET ROLE schema_sequence_owner", &[]).unwrap();
    engine
        .sql(
            "ALTER SEQUENCE sequence_source.ids OWNER TO schema_sequence_new_owner",
            &[],
        )
        .unwrap();
    engine.sql("RESET ROLE", &[]).unwrap();

    engine
        .sql(
            "GRANT USAGE ON SCHEMA sequence_source TO schema_sequence_new_owner",
            &[],
        )
        .unwrap();
    engine
        .sql("SET ROLE schema_sequence_new_owner", &[])
        .unwrap();
    assert_eq!(
        sqlstate(
            &engine,
            "ALTER SEQUENCE sequence_source.ids SET SCHEMA sequence_target",
        ),
        "42501"
    );
    engine.sql("RESET ROLE", &[]).unwrap();
    engine
        .sql(
            "GRANT CREATE ON SCHEMA sequence_target TO schema_sequence_new_owner",
            &[],
        )
        .unwrap();
    engine
        .sql("SET ROLE schema_sequence_new_owner", &[])
        .unwrap();
    engine
        .sql(
            "ALTER SEQUENCE sequence_source.ids SET SCHEMA sequence_target",
            &[],
        )
        .unwrap();
    engine.sql("RESET ROLE", &[]).unwrap();

    assert_eq!(
        scalar(
            &engine,
            "SELECT r.rolname AS v FROM pg_catalog.pg_namespace n JOIN pg_catalog.pg_roles r ON r.oid = n.nspowner WHERE n.nspname = 'sequence_source'",
        ),
        Value::Str("schema_acl_owner".into())
    );
    assert_eq!(
        scalar(
            &engine,
            "SELECT nspacl::text AS v FROM pg_catalog.pg_namespace WHERE nspname = 'sequence_source'",
        ),
        Value::Str("{schema_acl_owner=UC/schema_acl_owner,schema_sequence_owner=UC/schema_acl_owner,schema_sequence_new_owner=UC/schema_acl_owner}".into())
    );
    assert_eq!(
        scalar(
            &engine,
            "SELECT nspacl::text AS v FROM pg_catalog.pg_namespace WHERE nspname = 'sequence_target'",
        ),
        Value::Str("{schema_acl_owner=UC/schema_acl_owner,schema_sequence_new_owner=C/schema_acl_owner}".into())
    );
}

#[test]
fn sequence_schema_name_error_precedence_matches_postgresql() {
    let engine = Engine::new();
    for sql in [
        "SELECT nextval('missing_sequence_schema.ids')",
        "SELECT * FROM missing_sequence_schema.ids",
    ] {
        assert_eq!(sqlstate(&engine, sql), "42P01", "{sql}");
    }
    for sql in [
        "ALTER SEQUENCE missing_sequence_schema.ids CACHE 2",
        "DROP SEQUENCE missing_sequence_schema.ids",
        "GRANT USAGE ON SEQUENCE missing_sequence_schema.ids TO PUBLIC",
        "SELECT has_sequence_privilege('missing_sequence_schema.ids', 'USAGE')",
        "ALTER SEQUENCE pg_temp.missing_ids CACHE 2",
    ] {
        assert_eq!(sqlstate(&engine, sql), "3F000", "{sql}");
    }
    engine
        .sql(
            "ALTER SEQUENCE IF EXISTS missing_sequence_schema.ids CACHE 2",
            &[],
        )
        .unwrap();
    engine
        .sql("DROP SEQUENCE IF EXISTS missing_sequence_schema.ids", &[])
        .unwrap();
    assert_eq!(
        engine.take_sql_notices(),
        [
            uqa_engine::SQLNotice::notice("relation \"ids\" does not exist, skipping"),
            uqa_engine::SQLNotice::notice(
                "schema \"missing_sequence_schema\" does not exist, skipping"
            ),
        ]
    );
    engine
        .sql(
            "CREATE TEMP TABLE allocate_temp_namespace (id integer)",
            &[],
        )
        .unwrap();
    assert_eq!(
        sqlstate(&engine, "ALTER SEQUENCE pg_temp.missing_ids CACHE 2"),
        "42P01"
    );
}

#[test]
fn schema_grant_error_precedence_and_atomicity_match_postgresql() {
    let engine = Engine::new();
    for sql in [
        "CREATE ROLE schema_grant_owner",
        "CREATE ROLE schema_grant_user",
        "GRANT CREATE ON DATABASE uqa TO schema_grant_owner",
        "SET ROLE schema_grant_owner",
        "CREATE SCHEMA schema_grant_space",
        "RESET ROLE",
        "REVOKE CREATE ON DATABASE uqa FROM schema_grant_owner",
    ] {
        engine
            .sql(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    engine.sql("BEGIN READ ONLY", &[]).unwrap();
    assert_eq!(
        sqlstate(
            &engine,
            "GRANT USAGE ON SCHEMA schema_grant_missing TO schema_grant_missing_role",
        ),
        "25006"
    );
    engine.sql("ROLLBACK", &[]).unwrap();
    for (sql, expected) in [
        (
            "GRANT SELECT ON SCHEMA schema_grant_missing TO schema_grant_missing_role",
            "3F000",
        ),
        (
            "GRANT SELECT ON SCHEMA schema_grant_space TO schema_grant_missing_role",
            "42704",
        ),
        (
            "GRANT SELECT ON SCHEMA schema_grant_space TO schema_grant_user",
            "0LP01",
        ),
        (
            "GRANT USAGE ON SCHEMA schema_grant_space TO PUBLIC WITH GRANT OPTION",
            "0LP01",
        ),
        (
            "GRANT USAGE ON SCHEMA schema_grant_space, schema_grant_missing TO schema_grant_user",
            "3F000",
        ),
    ] {
        assert_eq!(sqlstate(&engine, sql), expected, "{sql}");
    }
    assert_eq!(
        scalar(
            &engine,
            "SELECT nspacl IS NULL AS v FROM pg_catalog.pg_namespace WHERE nspname = 'schema_grant_space'",
        ),
        Value::Bool(true),
        "multi-target failure must not mutate an earlier schema",
    );
    engine.sql("SET ROLE schema_grant_user", &[]).unwrap();
    engine
        .sql(
            "GRANT USAGE ON SCHEMA schema_grant_space TO schema_grant_user",
            &[],
        )
        .unwrap();
    assert_single_grant_warning(
        &engine,
        "no privileges were granted for \"schema_grant_space\"",
    );
}

#[test]
fn schema_checks_preserve_owned_sequence_and_noop_precedence() {
    let engine = Engine::new();
    for sql in [
        "CREATE ROLE schema_order_owner",
        "CREATE ROLE schema_order_new_owner",
        "CREATE SCHEMA schema_order_source",
        "CREATE SCHEMA schema_order_target",
        "GRANT USAGE, CREATE ON SCHEMA schema_order_source TO schema_order_owner",
        "GRANT schema_order_new_owner TO schema_order_owner WITH INHERIT FALSE, SET TRUE",
        "SET ROLE schema_order_owner",
        "CREATE SEQUENCE schema_order_source.ids",
        "CREATE TABLE schema_order_source.rows (id serial)",
        "RESET ROLE",
        "REVOKE CREATE ON SCHEMA schema_order_source FROM schema_order_owner",
        "SET ROLE schema_order_owner",
        "ALTER SEQUENCE schema_order_source.ids OWNER TO schema_order_owner",
    ] {
        engine
            .sql(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    for sql in [
        "ALTER SEQUENCE schema_order_source.rows_id_seq OWNER TO schema_order_new_owner",
        "ALTER SEQUENCE schema_order_source.rows_id_seq SET SCHEMA schema_order_source",
        "ALTER SEQUENCE schema_order_source.rows_id_seq SET SCHEMA schema_order_target",
        "ALTER SEQUENCE schema_order_source.rows_id_seq SET SCHEMA schema_order_missing",
    ] {
        assert_eq!(sqlstate(&engine, sql), "0A000", "{sql}");
    }
    assert_eq!(
        sqlstate(
            &engine,
            "ALTER SEQUENCE schema_order_source.ids OWNER TO schema_order_new_owner",
        ),
        "42501"
    );
    assert_eq!(
        sqlstate(
            &engine,
            "ALTER SEQUENCE schema_order_source.ids SET SCHEMA schema_order_source",
        ),
        "42501"
    );
}

#[test]
fn schema_acl_grant_paths_are_dependency_aware_transactional_and_durable() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("schema-sequence-security.db");
    {
        let engine = Engine::open(&database).unwrap();
        create_schema_acl_chain(&engine);
        let observer = Engine::open(&database).unwrap();
        verify_schema_acl_transaction_visibility(&engine, &observer);
        assert_eq!(sqlstate(&engine, "DROP ROLE schema_chain_owner"), "2BP01");
        assert_eq!(
            sqlstate(&engine, "DROP ROLE schema_chain_delegate"),
            "2BP01"
        );
        engine.sql("DROP ROLE schema_chain_leaf", &[]).unwrap();
    }
    let reopened = Engine::open(&database).unwrap();
    assert_schema_chain_acl(&reopened, SCHEMA_CHAIN_BASE_ACL);
}

const SCHEMA_CHAIN_BASE_ACL: &str =
    "{schema_chain_owner=UC/schema_chain_owner,schema_chain_delegate=U/schema_chain_owner}";
const SCHEMA_CHAIN_LEAF_ACL: &str = "{schema_chain_owner=UC/schema_chain_owner,schema_chain_delegate=U/schema_chain_owner,schema_chain_leaf=C/schema_chain_owner}";

fn create_schema_acl_chain(engine: &Engine) {
    for sql in [
        "CREATE ROLE schema_chain_owner",
        "CREATE ROLE schema_chain_delegate",
        "CREATE ROLE schema_chain_leaf",
        "GRANT CREATE ON DATABASE uqa TO schema_chain_owner",
        "SET ROLE schema_chain_owner",
        "CREATE SCHEMA schema_chain_space",
        "GRANT USAGE ON SCHEMA schema_chain_space TO schema_chain_delegate WITH GRANT OPTION",
        "RESET ROLE",
        "REVOKE CREATE ON DATABASE uqa FROM schema_chain_owner",
        "SET ROLE schema_chain_delegate",
        "GRANT USAGE ON SCHEMA schema_chain_space TO schema_chain_leaf",
        "RESET ROLE",
    ] {
        engine
            .sql(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    engine.sql("SET ROLE schema_chain_owner", &[]).unwrap();
    assert_eq!(
        sqlstate(
            engine,
            "REVOKE GRANT OPTION FOR USAGE ON SCHEMA schema_chain_space FROM schema_chain_delegate RESTRICT",
        ),
        "2BP01"
    );
    engine
        .sql(
            "REVOKE GRANT OPTION FOR USAGE ON SCHEMA schema_chain_space FROM schema_chain_delegate CASCADE",
            &[],
        )
        .unwrap();
    engine.sql("RESET ROLE", &[]).unwrap();
    assert_schema_chain_acl(engine, SCHEMA_CHAIN_BASE_ACL);
}

fn verify_schema_acl_transaction_visibility(engine: &Engine, observer: &Engine) {
    engine.sql("BEGIN", &[]).unwrap();
    grant_schema_create_to_leaf(engine);
    assert_schema_chain_acl(observer, SCHEMA_CHAIN_BASE_ACL);
    engine.sql("ROLLBACK", &[]).unwrap();
    assert_schema_chain_acl(engine, SCHEMA_CHAIN_BASE_ACL);

    grant_schema_create_to_leaf(engine);
    assert_schema_chain_acl(observer, SCHEMA_CHAIN_LEAF_ACL);
    for sql in [
        "SET ROLE schema_chain_owner",
        "REVOKE CREATE ON SCHEMA schema_chain_space FROM schema_chain_leaf",
        "RESET ROLE",
    ] {
        engine
            .sql(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    assert_schema_chain_acl(observer, SCHEMA_CHAIN_BASE_ACL);
}

fn grant_schema_create_to_leaf(engine: &Engine) {
    for sql in [
        "SET ROLE schema_chain_owner",
        "GRANT CREATE ON SCHEMA schema_chain_space TO schema_chain_leaf",
        "RESET ROLE",
    ] {
        engine
            .sql(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
}

fn assert_schema_chain_acl(engine: &Engine, expected: &str) {
    assert_eq!(
        scalar(
            engine,
            "SELECT nspacl::text AS v FROM pg_catalog.pg_namespace WHERE nspname = 'schema_chain_space'",
        ),
        Value::Str(expected.into())
    );
}
