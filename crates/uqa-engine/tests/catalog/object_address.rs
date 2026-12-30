//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog signatures, qualification and exact overload lookup before and after reopening.

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn object_addresses_match_postgresql(#[case] provider: usize) {
    crate::verify_with_reopen(
        provider,
        include_str!("../../../../tests/parity/pg18/object_addresses.expected.json"),
        crate::reopen_at_marker(),
    );
}

#[test]
fn catalog_addresses_preserve_relation_kinds_and_routine_visibility() {
    use uqa_core::Value;
    let db = uqa_engine::Engine::new();
    let query = |sql| {
        db.sql(sql, &[])
            .unwrap_or_else(|err| panic!("{sql}: {err}"))
    };
    query(
        "CREATE FOREIGN DATA WRAPPER addr_wrapper;
           CREATE SERVER addr_server FOREIGN DATA WRAPPER addr_wrapper;
           CREATE FOREIGN TABLE public.addr_remote (code integer) SERVER addr_server;
           CREATE FUNCTION public.key_ref(integer) RETURNS integer LANGUAGE SQL AS 'SELECT $1';
           CREATE FUNCTION pg_temp.key_ref(integer) RETURNS integer LANGUAGE SQL AS 'SELECT $1+1';
           SET search_path=pg_temp,public,pg_catalog",
    );
    for sql in [
        "SELECT objid='public.addr_remote'::regclass::oid AND objsubid=1 AS matched FROM pg_get_object_address('foreign table column',ARRAY['public','addr_remote','code'],'{}')",
        "SELECT objid='sum(integer)'::regprocedure::oid AS matched FROM pg_get_object_address('function',ARRAY['pg_catalog','sum'],ARRAY['integer'])",
        "SELECT objid='public.key_ref(integer)'::regprocedure::oid AS matched FROM pg_get_object_address('function',ARRAY['key_ref'],ARRAY['integer'])",
        "SELECT objid<>'public.key_ref(integer)'::regprocedure::oid AS matched FROM pg_get_object_address('function',ARRAY['pg_temp','key_ref'],ARRAY['integer'])",
        "SELECT 'key_ref(integer)'::regprocedure::oid='public.key_ref(integer)'::regprocedure::oid AS matched",
    ] {
        assert_eq!(query(sql).rows[0]["matched"], Value::Bool(true), "{sql}");
    }
}
