//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{explain, Engine, Provider, Value, JSON};

fn scans(plan: &JSON) -> Vec<f64> {
    plan["Node Executions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| node["Node Type"] == "Relation Scan")
        .map(|node| node["Actual Rows"].as_f64().unwrap() * node["Actual Loops"].as_f64().unwrap())
        .collect()
}

fn index_counts(db: &Engine, index: &str) -> (i64, i64) {
    db.sql("SELECT pg_stat_force_next_flush()", &[]).unwrap();
    let result = db
        .sql(
            &format!(
        "SELECT idx_scan, idx_tup_read FROM pg_stat_user_indexes WHERE indexrelname = '{index}'"
    ),
            &[],
        )
        .unwrap();
    let (Some(Value::Int(scans)), Some(Value::Int(rows))) =
        (result.value_at(0, 0), result.value_at(0, 1))
    else {
        panic!("missing statistics for {index}");
    };
    (*scans, *rows)
}

fn check_parts(db: &Engine, query: &str, keys: &[&str]) {
    let result = db.sql(query, &[]).unwrap();
    assert_eq!(result.rows.len(), keys.len() * 2, "{query}");
    let mut actual = result
        .rows
        .iter()
        .map(|row| {
            let (Value::Str(id), Value::Int(part)) = (&row["id"], &row["part"]) else {
                panic!("unexpected part {row:?}");
            };
            (id.as_str(), *part)
        })
        .collect::<Vec<_>>();
    actual.sort_unstable();
    let expected = keys
        .iter()
        .flat_map(|&key| [(key, 1), (key, 2)])
        .collect::<Vec<_>>();
    assert_eq!(actual, expected, "{query}");
}

fn text_lookups(db: &Engine) {
    let correlated = "SELECT p.id, (SELECT count(*) FROM parts c WHERE c.id=p.id) AS n FROM parents p ORDER BY p.id";
    let result = db.sql(correlated, &[]).unwrap();
    assert_eq!(result.rows.len(), 3);
    assert_eq!(result.rows[0]["n"], Value::Int(2));
    assert_eq!(result.rows[1]["n"], Value::Int(2));
    assert_eq!(result.rows[2]["n"], Value::Int(0));
    let plan = explain(db, correlated);
    assert_eq!(scans(&plan).iter().sum::<f64>(), 7.0, "{plan}");
    let nested = r#"SELECT count(*) FROM parents p WHERE EXISTS (
        SELECT 1 FROM parts c WHERE p.id=c.id AND c.tag IN
        (SELECT value FROM jsonb_array_elements_text('["t7"]'::jsonb) AS tags(value)))"#;
    assert_eq!(
        db.sql(nested, &[]).unwrap().value_at(0, 0),
        Some(&Value::Int(1))
    );
    let plan = explain(db, nested);
    assert!(scans(&plan).iter().sum::<f64>() <= 7.0, "{plan}");
    for query in [
        "SELECT id, part FROM parts WHERE id = ANY(ARRAY['k7','k9'])",
        "SELECT id, part FROM public.parts c WHERE c.id = ANY('{k7,k9}'::text[])",
        "SELECT id, part FROM parts WHERE id = ANY(ARRAY['k9',NULL,'k7','k9']::text[])",
        "SELECT id, part FROM parts WHERE id IN (SELECT unnest(ARRAY['k7','k9']))",
        "EXECUTE part_keys(ARRAY['k7','k9'])",
    ] {
        check_parts(db, query, &["k7", "k9"]);
        let plan = explain(db, query);
        assert_eq!(scans(&plan), [4.0], "{query} {plan}");
    }
    for (argument, keys) in [
        ("ARRAY['k9']", &["k9"][..]),
        ("ARRAY['k2','k2',NULL]", &["k2"][..]),
        ("ARRAY[]::text[]", &[]),
        ("NULL", &[]),
    ] {
        let query = format!("EXECUTE part_keys({argument})");
        check_parts(db, &query, keys);
    }
    let nulls = db.sql("SELECT NULL::text = ANY(ARRAY[]::text[]) AS empty_set, 'missing'=ANY(ARRAY['k7',NULL]) AS unknown", &[]).unwrap();
    assert_eq!(nulls.rows[0]["empty_set"], Value::Bool(false));
    assert_eq!(nulls.rows[0]["unknown"], Value::Null);
}

fn tuple_projection(db: &Engine, projected: u64, fetched: u64) {
    let held = || crate::tests::index_columns::held_fields(db, "packets");
    let fields = held();
    let resident = ["k", "kind"]
        .iter()
        .all(|field| fields.iter().any(|(name, _)| name == field));
    assert_eq!(resident, projected == 1, "{fields:?}");
    let covered = "SELECT k, kind FROM packets WHERE k='shared' AND kind='ok'";
    let plan = explain(db, covered);
    assert_eq!(plan["Plan"]["Node Type"], "Index Only Scan", "{plan}");
    let observed = plan["Node Executions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node.get("Index-only Rows").is_some())
        .unwrap_or_else(|| panic!("missing projection for {plan}"));
    assert_eq!(observed["Index-only Rows"], projected, "{plan}");
    assert_eq!(observed["Heap Fetches"], fetched, "{plan}");
    if !resident {
        assert_eq!(held(), fields, "projection must not load cold indexes");
    }
    let locked = explain(db, &format!("{covered} FOR UPDATE"));
    assert_eq!(
        locked["Plan"]["Plans"][0]["Node Type"], "Index Scan",
        "{locked}"
    );
    assert!(
        locked["Node Executions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|node| node.get("Index-only Rows").is_none()),
        "{locked}"
    );
    for comparison in ["k=('shared' COLLATE folded)", "('shared' COLLATE folded)=k"] {
        let query = format!("SELECT k FROM packets WHERE {comparison} AND kind='ok' ORDER BY k");
        let result = db.sql(&query, &[]).unwrap();
        assert_eq!(result.rows.len(), 2, "{query}");
        assert_eq!(result.rows[0]["k"], Value::Str("SHARED".into()));
        assert_eq!(result.rows[1]["k"], Value::Str("shared".into()));
    }
}

fn facet_lookup(db: &Engine) {
    let query = "SELECT uqa_facets(kind) FROM packets WHERE k='shared' AND kind='ok'";
    let before = index_counts(db, "packets_pkey");
    let result = db.sql(query, &[]).unwrap();
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0]["facet_value"], Value::Str("ok".into()));
    assert_eq!(result.rows[0]["facet_count"], Value::Int(1));
    let after = index_counts(db, "packets_pkey");
    assert_eq!((after.0 - before.0, after.1 - before.1), (1, 1));
    let plan = explain(db, query);
    let scan = plan["Node Executions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["Node Type"] == "Facet Scan")
        .unwrap_or_else(|| panic!("{plan}"));
    assert_eq!(scan["Actual Rows"].as_f64(), Some(1.0), "{plan}");
    let rejected = db.sql(&format!("{query} AND body='other'"), &[]).unwrap();
    assert!(rejected.rows.is_empty());
}

fn check_prefix_ranges(db: &Engine) {
    use crate::SQLParam;

    let other = index_counts(db, "samples_pkey");
    let params = [
        SQLParam::Scalar(Value::Str("a".into())),
        SQLParam::Scalar(Value::Int(3)),
    ];
    for (query, expected) in [
        ("SELECT ts FROM samples WHERE stream=$1 AND seq<=$2 ORDER BY seq,k LIMIT 2", vec![1, 2]),
        ("SELECT ts FROM samples WHERE $2<=seq AND $1=stream ORDER BY seq DESC,k LIMIT 2", vec![2, 2]),
        ("SELECT ts FROM samples WHERE stream=$1 AND seq BETWEEN 2 AND $2 ORDER BY seq,k LIMIT 2", vec![2, 2]),
        ("SELECT ts FROM samples WHERE stream=$1 AND seq<=$2", vec![1, 2, 2]),
        ("SELECT ts FROM samples WHERE stream=$1 AND seq>$2 AND seq<=4", vec![2]),
    ] {
        let before = index_counts(db, "by_stream");
        let result = db.sql(query, &params).unwrap();
        let actual: Vec<_> = result.rows.iter().map(|row| row["ts"].clone()).collect();
        assert_eq!(actual, expected.into_iter().map(Value::Int).collect::<Vec<_>>(), "{query}");
        let after = index_counts(db, "by_stream");
        assert_eq!(after.0 - before.0, 1, "{query}");
        assert!((1..=4).contains(&(after.1 - before.1)), "{query}: {before:?} -> {after:?}");
    }
    assert_eq!(index_counts(db, "samples_pkey"), other);
    let plan = explain(db, "SELECT ts FROM samples WHERE stream='a' AND seq<=3");
    let scan = &plan["Plan"];
    assert_eq!(scan["Index Name"], "by_stream", "{plan}");
    let condition = scan["Index Cond"].as_str().unwrap();
    assert!(
        condition.contains("stream") && !condition.contains("seq"),
        "{plan}"
    );
    assert!(scan["Filter"].as_str().unwrap().contains("seq"), "{plan}");
    assert_eq!(scan["Actual Rows"], 3, "{plan}");
    assert_eq!(scan["Rows Removed by Filter"], 1, "{plan}");
}

fn conjuncts(db: &Engine) {
    check_prefix_ranges(db);
    let query = "SELECT body FROM packets p WHERE p.kind='ok' AND 'shared'=p.k";
    let before = index_counts(db, "packets_pkey");
    let result = db.sql(query, &[]).unwrap();
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0]["body"], Value::Str("match".into()));
    let after = index_counts(db, "packets_pkey");
    assert_eq!((after.0 - before.0, after.1 - before.1), (1, 1));
    facet_lookup(db);
    let page = "SELECT k FROM samples WHERE (ts<2 OR (ts=2 AND k>'c')) AND stream='a' ORDER BY ts DESC,k ASC LIMIT 2";
    let unrelated = index_counts(db, "samples_pkey");
    let stream = index_counts(db, "by_stream");
    let result = db.sql(page, &[]).unwrap();
    assert_eq!(result.rows.len(), 2);
    assert_eq!(result.rows[0]["k"], Value::Str("d".into()));
    assert_eq!(result.rows[1]["k"], Value::Str("a".into()));
    assert_eq!(index_counts(db, "samples_pkey"), unrelated);
    let after = index_counts(db, "by_stream");
    assert_eq!((after.0 - stream.0, after.1 - stream.1), (1, 4));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn bounded_text_and_conjunct_access(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("bounds.db"));
    db.drive_statistics_manually();
    db.sql("CREATE TABLE parents(id text PRIMARY KEY);
            CREATE TABLE parts(id text, part integer, tag text, PRIMARY KEY(id, part));
            INSERT INTO parents VALUES ('k7'),('k9'),('missing');
            INSERT INTO parts SELECT 'k'||i, j, 't'||i FROM generate_series(1,64) g(i) CROSS JOIN generate_series(1,2) h(j);
            CREATE TABLE packets(k text, kind text, body text, PRIMARY KEY(k,kind));
            INSERT INTO packets SELECT 'k'||i, 'ok', 'other' FROM generate_series(1,64) g(i);
            INSERT INTO packets SELECT 'shared', 'x'||i, 'other' FROM generate_series(1,64) g(i);
            INSERT INTO packets VALUES ('shared','ok','match'),('SHARED','ok','folded');
            CREATE COLLATION folded (provider=icu, locale='und-u-ks-level2', deterministic=false);
            CREATE TABLE samples(k text PRIMARY KEY, stream text, ts bigint, seq bigint);
            CREATE INDEX by_stream ON samples(stream,seq,k);
            INSERT INTO samples VALUES ('a','a',1,1),('b','a',2,2),('c','a',2,3),('d','a',2,4);
            INSERT INTO samples SELECT 'z'||i, 'b', 2, i FROM generate_series(1,128) g(i);
            PREPARE part_keys(text[]) AS SELECT id, part FROM parts WHERE id=ANY($1)", &[]).unwrap();
    text_lookups(&db);
    conjuncts(&db);
    tuple_projection(&db, 1, 0);
    db.sql(
        "ANALYZE parts; ANALYZE packets; ANALYZE samples; SET plan_cache_mode=force_generic_plan",
        &[],
    )
    .unwrap();
    text_lookups(&db);
    conjuncts(&db);
    tuple_projection(&db, 1, 0);
    db.sql(
        "BEGIN; UPDATE packets SET kind='changed' WHERE k='shared' AND kind='ok'",
        &[],
    )
    .unwrap();
    let check = db
        .sql(
            "SELECT body FROM packets WHERE k='shared' AND kind='changed'",
            &[],
        )
        .unwrap();
    assert_eq!(check.rows[0]["body"], Value::Str("match".into()));
    assert!(db
        .sql(
            "SELECT body FROM packets WHERE kind='ok' AND k='shared'",
            &[]
        )
        .unwrap()
        .rows
        .is_empty());
    db.sql("ROLLBACK", &[]).unwrap();
    conjuncts(&db);
    // Rollback retires the column projections. The tuple key still finds the one row.
    tuple_projection(&db, 0, 1);
    db.sql(
        "CREATE SCHEMA shadow;
            CREATE TABLE shadow.packets(k text, kind text);
            SET search_path = shadow, public",
        &[],
    )
    .unwrap();
    let local = "SELECT k, kind FROM packets WHERE k='shared' AND kind='ok'";
    let public = "SELECT k, kind FROM public.packets WHERE k='shared' AND kind='ok'";
    assert!(db.sql(local, &[]).unwrap().rows.is_empty());
    assert_eq!(db.sql(public, &[]).unwrap().rows.len(), 1);
    assert_eq!(explain(&db, local)["Plan"]["Node Type"], "Seq Scan");
    assert_eq!(explain(&db, public)["Plan"]["Index Name"], "packets_pkey");
    db.sql(
        "CREATE FUNCTION shadow.uqa_facets(text) RETURNS text LANGUAGE SQL AS 'SELECT upper($1)'",
        &[],
    )
    .unwrap();
    for name in ["shadow.uqa_facets", "uqa_facets"] {
        let query = format!(
            "SELECT {name}(kind) AS value FROM public.packets WHERE k='shared' AND kind='ok'"
        );
        let result = db.sql(&query, &[]).unwrap();
        assert_eq!(result.rows[0]["value"], Value::Str("OK".into()));
    }
    let builtin = db
        .sql(
            "SELECT pg_catalog.uqa_facets(kind) FROM public.packets WHERE k='shared' AND kind='ok'",
            &[],
        )
        .unwrap();
    assert_eq!(builtin.rows[0]["facet_count"], Value::Int(1));
}
