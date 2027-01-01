//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::{tests::providers::Provider, Engine};
use uqa_core::Value;

pub(super) fn scan(db: &Engine, query: &str) -> Vec<String> {
    scan_text(db, query, false)
}

fn scan_text(db: &Engine, query: &str, verbose: bool) -> Vec<String> {
    db.sql(
        &format!("EXPLAIN (COSTS OFF, VERBOSE {verbose}) {query}"),
        &[],
    )
    .unwrap()
    .rows
    .into_iter()
    .map(|row| {
        let Value::Str(line) = &row["QUERY PLAN"] else {
            panic!("TEXT result")
        };
        line.clone()
    })
    .collect()
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn explain_access_follows_restored_index_identities(
    #[case] provider: Provider,
    #[values(3, 480)] population: i32,
) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(&format!("CREATE TABLE cargo(id integer PRIMARY KEY, code text, destination text);
                    INSERT INTO cargo SELECT i, 'c-' || i, 'd-' || i FROM generate_series(1,{population}) AS g(i);
                    CREATE INDEX old_code ON cargo(code);
                    ANALYZE cargo"), &[]).unwrap();
        },
        |db| {
            db.sql(
                "DROP INDEX old_code;
                    UPDATE cargo SET code='redirected' WHERE id=1;
                    DELETE FROM cargo WHERE id=2;
                    INSERT INTO cargo VALUES(1001,'c-1001','d-1001');
                    CREATE INDEX \"New.destination\" ON cargo(destination);
                    ANALYZE cargo",
                &[],
            )
            .unwrap();
        },
        |db| {
            [
                scan(db, "SELECT id FROM cargo WHERE id=3"),
                scan(db, "SELECT code FROM cargo WHERE code='c-3'"),
                scan(db, "SELECT destination FROM cargo WHERE destination='d-3'"),
            ]
        },
    );
    assert_eq!(initial[0], changed[0]);
    if population == 3 {
        for plan in initial.iter().chain(&changed) {
            assert_eq!(plan[0], "Seq Scan on cargo");
        }
        return;
    }
    assert_eq!(initial[0][0], "Index Only Scan using cargo_pkey on cargo");
    assert_eq!(initial[1][0], "Index Only Scan using old_code on cargo");
    assert_eq!(changed[1][0], "Seq Scan on cargo");
    assert_eq!(initial[2][0], "Seq Scan on cargo");
    assert_eq!(
        changed[2][0],
        "Index Only Scan using \"New.destination\" on cargo"
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn analyzed_text_widths_choose_the_restored_heap_path(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE parcels(id text PRIMARY KEY, route text NOT NULL) WITH (autovacuum_enabled=false);
                 INSERT INTO parcels SELECT 'i'||i,'r'||i FROM generate_series(1,96) AS g(i);
                 ANALYZE parcels",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "BEGIN;
                 SAVEPOINT prior;
                 UPDATE parcels SET route='discarded';
                 ROLLBACK TO SAVEPOINT prior;
                 UPDATE parcels SET route=repeat('long',150) WHERE id NOT IN ('i77','i88');
                 DELETE FROM parcels WHERE id='i88';
                 INSERT INTO parcels VALUES ('new', repeat('long',150));
                 ANALYZE parcels;
                 COMMIT;
                 ANALYZE parcels",
                &[],
            )
            .unwrap();
        },
        |db| {
            let estimates = [
                "SELECT route FROM parcels WHERE id='i77'",
                "SELECT p.route AS id FROM public.parcels AS p WHERE p.id='i77'",
                "SELECT p.* FROM parcels AS p WHERE id='i77'",
                "SELECT p.route,p.id,p.route FROM parcels AS p WHERE id='i77'",
                "SELECT route FROM parcels WHERE id='i77' LIMIT 1",
                "SELECT id FROM parcels WHERE id='i77'",
                "SELECT p.name FROM parcels AS p(key,name) WHERE p.key='i77'",
                "WITH parcels AS (SELECT 'i77'::text AS id, 'other'::text AS route) SELECT route FROM parcels WHERE id='i77'",
                "SELECT length(route) FROM parcels WHERE id='i77'",
                "SELECT p.id FROM parcels AS p(route,id) WHERE p.route='i77'",
                "SELECT key AS id FROM parcels AS p(key) WHERE p.key='i77'",
                "SELECT p.* FROM parcels AS p(key,name) WHERE p.key='i77'",
                "SELECT length(route)+length(id) FROM parcels WHERE id='i77'",
                "SELECT length(route),lower(id) FROM parcels WHERE id='i77'",
                "SELECT upper(route) FROM parcels WHERE id='i77'",
                "SELECT 'i77'::text AS id, 'other'::text AS route",
                "SELECT 1",
            ]
            .map(|query| parcel_plan(db, query));
            let swapped = "SELECT p.* FROM parcels AS p(route,id) WHERE p.route='i77'";
            check_scan_targets(db, swapped);
            let named = db.sql(swapped, &[]).unwrap();
            let text = scan(db, swapped);
            assert!(
                text.iter()
                    .any(|line| line.ends_with("(route = 'i77'::text)")),
                "{text:?}"
            );
            assert_eq!(named.rows[0]["route"], Value::Str("i77".into()));
            assert_eq!(named.rows[0]["id"], Value::Str("r77".into()));
            let rows = db.sql("SELECT id,length(route) FROM parcels WHERE id IN ('i11','i77','i88','new') ORDER BY id", &[]).unwrap();
            (estimates, rows.rows)
        },
    );
    // PostgreSQL 18.4, with the same statements and ANALYZE at each snapshot.
    for ((plans, _), access, key, start, end, extra, route) in [
        (&initial, "Seq Scan", "Seq Scan", 0.0, 2.2, 2.21, 3),
        (
            &changed,
            "Index Scan",
            "Index Only Scan",
            0.14,
            8.16,
            8.17,
            597,
        ),
    ] {
        let expected = [
            (access, route, end),
            (access, route, end),
            (access, route + 3, end),
            (access, 2 * route + 3, end),
            ("Limit", route, end),
            (key, 3, end),
            (access, route, end),
            ("Result", 32, 0.01),
            (access, 4, end),
            (access, route, end),
            (key, 3, end),
            (access, route + 3, end),
            (access, 4, extra),
            (access, 36, extra),
            (access, 32, end),
            ("Result", 64, 0.01),
            ("Result", 4, 0.01),
        ];
        for (actual, (path, width, cost)) in plans.iter().zip(expected) {
            let startup = if path == "Result" { 0.0 } else { start };
            assert_eq!(actual, &(path.to_owned(), startup, cost, 1.0, width));
        }
    }
    assert_ne!(initial.1, changed.1);
}

fn explain_parcels(db: &Engine, query: &str, costs: bool) -> serde_json::Value {
    explain_json(db, query, &format!("COSTS {costs}"))
}

fn explain_json(db: &Engine, query: &str, options: &str) -> serde_json::Value {
    let raw = db
        .sql(
            &format!("EXPLAIN (VERBOSE, {options}, FORMAT JSON) {query}"),
            &[],
        )
        .unwrap();
    let Some(Value::Json(text)) = raw.value_at(0, 0) else {
        panic!("missing JSON plan");
    };
    let mut document: serde_json::Value = serde_json::from_str(text).unwrap();
    document[0]["Plan"].take()
}

fn check_scan_costs(db: &Engine) {
    let document = |query: &str| explain_parcels(db, query, true);
    let heap = document("SELECT route FROM parcels");
    assert_eq!(heap["Node Type"], "Seq Scan");
    assert_eq!(heap["Plan Rows"].as_f64(), Some(96.0));
    // The cost of a single computed target belongs to the scan. Sorting
    // consumes all its input, even when LIMIT needs only the first rows.
    let ordered = document("SELECT lower(route) AS label FROM parcels ORDER BY label");
    let limited =
        document("SELECT lower(route) AS label FROM parcels ORDER BY label DESC LIMIT 10");
    assert_eq!(ordered["Node Type"], "Sort", "{ordered}");
    assert_eq!(limited["Node Type"], "Limit", "{limited}");
    let top = &limited["Plans"][0];
    let child = &ordered["Plans"][0];
    assert_eq!(top["Node Type"], "Sort");
    assert_eq!(top["Plan Rows"].as_f64(), Some(96.0));
    assert_eq!(limited["Plan Rows"].as_f64(), Some(10.0));
    assert_eq!(child["Total Cost"], top["Plans"][0]["Total Cost"]);
    assert_eq!(child["Node Type"], "Seq Scan");
    assert_eq!(child["Plan Width"], 32);
    let costs = |node: &serde_json::Value| {
        (
            node["Startup Cost"].as_f64().unwrap(),
            node["Total Cost"].as_f64().unwrap(),
        )
    };
    assert_eq!(
        (costs(child).1 * 100.0).round() as i64 - (costs(&heap).1 * 100.0).round() as i64,
        24
    );
    let point = document("SELECT upper(route) FROM parcels WHERE id='i77' ORDER BY route");
    assert_eq!(point["Node Type"], "Sort");
    assert_eq!(point["Plan Rows"].as_f64(), Some(1.0));
    assert_eq!(
        point["Plan Width"],
        heap["Plan Width"].as_u64().unwrap() + 32
    );
    let range = document("SELECT route FROM parcels WHERE id>'i85' ORDER BY route");
    let computed =
        document("SELECT lower(route) AS label FROM parcels WHERE id>'i85' ORDER BY label");
    for plan in [&range, &computed] {
        assert_eq!(plan["Node Type"], "Sort", "{plan}");
        assert_eq!(plan["Plans"][0]["Node Type"], "Seq Scan", "{plan}");
        assert_eq!(plan["Plans"][0]["Plan Rows"].as_f64(), Some(12.0));
    }
    let mixed = document("SELECT id, length(route) AS n FROM parcels ORDER BY n NULLS FIRST");
    let hidden = document("SELECT route FROM parcels ORDER BY lower(route)");
    let repeated = document(
        "SELECT length(route) FROM parcels ORDER BY length(route)+1, length(route)+1 LIMIT 4",
    );
    for (plan, width) in [
        (&mixed, 7),
        (&hidden, heap["Plan Width"].as_u64().unwrap() + 32),
        (&repeated, 8),
    ] {
        assert_eq!(plan["Plan Width"], width, "{plan}");
        assert_eq!(plan["Plans"][0]["Plan Width"], width, "{plan}");
    }
    assert_eq!(hidden["Plans"][0]["Total Cost"], child["Total Cost"]);
    assert_eq!(repeated["Plans"][0]["Plans"][0]["Plan Width"], 8);
    let pages = db
        .sql("SELECT relpages FROM pg_class WHERE relname='parcels'", &[])
        .unwrap()
        .rows;
    if heap["Plan Width"] == 3 {
        assert_eq!(pages[0]["relpages"], Value::Int(1));
        assert_eq!(costs(&point), (2.21, 2.22));
        assert_eq!(costs(&range), (2.42, 2.45));
        assert_eq!(costs(&computed), (2.45, 2.48));
        assert_eq!(costs(&mixed), (5.36, 5.60));
        assert_eq!(costs(&hidden), (5.36, 5.60));
        assert_eq!(costs(&repeated), (4.12, 4.13));
        assert_eq!(costs(&heap), (0.0, 1.96));
        assert_eq!(costs(&ordered), (5.36, 5.60));
        assert_eq!(costs(top), (4.27, 4.51));
        assert_eq!(costs(&limited), (4.27, 4.30));
    } else {
        assert_eq!(pages[0]["relpages"], Value::Int(9));
        assert_eq!(costs(&heap), (0.0, 9.96));
        assert_eq!(costs(&point), (8.17, 8.18));
        assert_eq!(costs(&range), (10.42, 10.45));
        assert_eq!(costs(&computed), (10.45, 10.48));
        assert_eq!(costs(&hidden), (13.36, 13.60));
    }
}

fn check_scan_targets(db: &Engine, swapped: &str) {
    use serde_json::json;
    let explain = |query, format| {
        db.sql(
            &format!("EXPLAIN (COSTS OFF, VERBOSE, FORMAT {format}) {query}"),
            &[],
        )
        .unwrap()
    };
    let json_plan = |query: &str| explain_parcels(db, query, false);
    check_scan_costs(db);
    let result = json_plan("WITH parcels AS (SELECT 'i77'::text AS id, 'other'::text AS route) SELECT route FROM parcels WHERE id='i77'");
    assert_eq!(result["Output"], json!(["'other'::text"]));
    assert_eq!(json_plan("SELECT 1")["Output"], json!(["1"]));
    let plan = json_plan(swapped);
    assert_eq!(plan["Output"], json!(["route", "id"]));
    assert_eq!(
        plan.get("Filter").or_else(|| plan.get("Index Cond")),
        Some(&json!("(p.route = 'i77'::text)"))
    );
    let locked = json_plan("SELECT id FROM parcels AS p WHERE p.id = 'i77' FOR UPDATE");
    assert_eq!(locked["Output"], json!(["id", "ctid"]));
    assert_eq!(locked["Plans"][0]["Output"], locked["Output"]);
    check_order_targets(&json_plan);
    let aggregate = json_plan("SELECT count(*) FROM parcels WHERE id > 'i12'");
    assert_eq!(aggregate["Strategy"], "Plain");
    assert_eq!(aggregate["Partial Mode"], "Simple");
    let grouped = json_plan("SELECT DISTINCT route FROM parcels WHERE 'i4' < id");
    assert_eq!(grouped["Strategy"], "Hashed", "{grouped}");
    assert_eq!(grouped["Group Key"], json!(["parcels.route"]));
    for direction in ["ASC", "DESC"] {
        let order =
            format!("SELECT route FROM parcels WHERE id>'i08' ORDER BY id {direction},route");
        let query = format!("{order} LIMIT 10");
        let plan = json_plan(&query);
        let sort = &plan["Plans"][0];
        assert_eq!(sort["Node Type"], "Incremental Sort", "{plan}");
        assert_eq!(sort["Presorted Key"], json!(["parcels.id"]));
        assert_eq!(sort["Plans"][0]["Node Type"], "Index Scan");
        let ordered = db.sql(&query, &[]).unwrap();
        let complete = db.sql(&order, &[]).unwrap();
        assert_eq!(ordered.rows, complete.rows[..10]);
    }
    assert_eq!(aggregate["Output"], json!(["count(*)"]));
    let input = &aggregate["Plans"][0];
    let expected = if input["Node Type"] == "Index Only Scan" {
        json!(["id"])
    } else {
        json!(["id", "route"])
    };
    assert_eq!(input["Output"], expected);
    let ordinary = scan(db, swapped);
    assert!(!ordinary
        .iter()
        .any(|line| line.trim_start().starts_with("Output:")));
    let text = scan_text(db, swapped, true);
    assert_eq!(text[1].trim(), "Output: route, id");
    for (format, expected) in [
        ("XML", ["<Output>", "<Item>route</Item>", "<Item>id</Item>"]),
        ("YAML", ["Output:", r#"- "route""#, r#"- "id""#]),
    ] {
        let raw = explain(swapped, format);
        let Some(Value::Str(text)) = raw.value_at(0, 0) else {
            panic!("missing {format} plan")
        };
        let lines = text.lines().map(str::trim).collect::<Vec<_>>();
        assert!(
            lines.windows(expected.len()).any(|lines| lines == expected),
            "{text}"
        );
    }
}

fn check_order_targets(json_plan: &impl Fn(&str) -> serde_json::Value) {
    use serde_json::json;
    let sorted = json_plan(
        "SELECT p.name, p.name FROM parcels AS p(key,name) WHERE key = 'i77' ORDER BY key DESC",
    );
    assert_eq!(sorted["Output"], json!(["name", "name", "key"]));
    assert_ne!(sorted["Node Type"], "Sort", "{sorted}");
    let fixed = json_plan(
        "SELECT route,id AS k FROM parcels AS p WHERE 'i77'=p.id ORDER BY 2 DESC LIMIT 1",
    );
    assert_ne!(fixed["Plans"][0]["Node Type"], "Sort", "{fixed}");
    let shadow = json_plan("SELECT p.route AS id FROM parcels p WHERE id='i77' ORDER BY id DESC");
    assert_eq!(shadow["Sort Key"], json!(["p.route DESC"]), "{shadow}");
    let mixed_keys = json_plan("SELECT id FROM parcels p WHERE id='i77' ORDER BY id, route");
    assert_eq!(mixed_keys["Sort Key"], json!(["p.route"]), "{mixed_keys}");
    let variable = json_plan("SELECT route,id FROM parcels p WHERE route=id ORDER BY route DESC");
    assert_eq!(variable["Sort Key"], json!(["p.route DESC"]), "{variable}");
    let casts = json_plan("SELECT id::varchar(3), route::text, id::varchar, 'a'::varchar(2) FROM parcels ORDER BY id::varchar(3)");
    assert_eq!(
        casts["Output"],
        json!([
            "((id)::character varying(3))",
            "route",
            "((id)::character varying)",
            "'a'::character varying(2)"
        ]),
        "{casts}"
    );
    assert_eq!(casts["Plans"][0]["Output"][1], "route");
    let collated = json_plan(r#"SELECT id FROM parcels p WHERE id='i77' ORDER BY id COLLATE "C""#);
    assert_eq!(
        collated["Output"],
        json!(["id", "((id)::text)"]),
        "{collated}"
    );
    assert_eq!(collated["Plans"][0]["Output"], json!(["id", "id"]));
    assert_eq!(collated["Sort Key"], json!([r#"p.id COLLATE "C""#]));
    let same =
        json_plan(r#"SELECT id FROM parcels p WHERE id COLLATE "C"='i77' ORDER BY id COLLATE "C""#);
    assert_eq!(same["Output"], json!(["id", "id"]), "{same}");
    assert!(same.get("Sort Key").is_none(), "{same}");
    assert_eq!(
        same.get("Filter").or_else(|| same.get("Index Cond")),
        Some(&json!("((p.id)::text = 'i77'::text)")),
        "{same}"
    );
    let ordinal = json_plan("SELECT p.name AS key FROM parcels AS p(key,name) ORDER BY 1");
    assert_eq!(ordinal["Output"], json!(["name"]));
    let computed = json_plan("SELECT length(route),lower(id) AS other FROM parcels ORDER BY other DESC NULLS LAST LIMIT 2");
    let sort = &computed["Plans"][0];
    assert_eq!(
        computed["Output"],
        json!(["(length(route))", "(lower(id))"])
    );
    assert_eq!(sort["Output"], computed["Output"]);
    assert_eq!(
        sort["Sort Key"],
        json!(["(lower(parcels.id)) DESC NULLS LAST"])
    );
    assert_eq!(
        sort["Plans"][0]["Output"],
        json!(["length(route)", "lower(id)"])
    );
    let mixed = json_plan(
        "SELECT length(route)+1 AS k, id, 'hi'::text, 9 FROM parcels ORDER BY 1 NULLS FIRST",
    );
    assert_eq!(
        mixed["Output"],
        json!(["((length(route) + 1))", "id", "'hi'::text", "9"])
    );
    assert_eq!(
        mixed["Sort Key"],
        json!(["((length(parcels.route) + 1)) NULLS FIRST"])
    );
}

fn parcel_plan(db: &Engine, query: &str) -> (String, f64, f64, f64, u64) {
    let result = db
        .sql(&format!("EXPLAIN (FORMAT JSON) {query}"), &[])
        .unwrap();
    let Some(Value::Json(text)) = result.value_at(0, 0) else {
        panic!("missing JSON plan");
    };
    let document: serde_json::Value = serde_json::from_str(text).unwrap();
    let plan = &document[0]["Plan"];
    (
        plan["Node Type"].as_str().unwrap().to_owned(),
        plan["Startup Cost"].as_f64().unwrap(),
        plan["Total Cost"].as_f64().unwrap(),
        plan["Plan Rows"].as_f64().unwrap(),
        plan["Plan Width"].as_u64().unwrap(),
    )
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn limited_ranges_bind_the_composite_key_after_restore(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE parcels(code text, part text, payload text, PRIMARY KEY(code, part));
                 INSERT INTO parcels SELECT 'p' || g::text, s, repeat('x', 1000)
                   FROM generate_series(1001,1096) AS ids(g), (VALUES ('d'), ('s')) AS parts(s)",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE parcels SET code='p1097' WHERE code='p1096' AND part='d';
                 DELETE FROM parcels WHERE code='p1095' AND part='s';
                 INSERT INTO parcels VALUES ('p1098','s','new');
                 ANALYZE parcels",
                &[],
            )
            .unwrap();
        },
        |db| {
            let read = |condition, bound| parcel_keys(db, condition, bound);
            let after = read("code > $1", "p1094");
            assert_eq!(after, read("$1 < code", "p1094"));
            let broad = read("parcels.code > $1", "p1001");
            assert_eq!(broad.len(), 9);
            assert!(broad.iter().all(|pair| pair.as_str() >= "p1002/"));
            assert_eq!(read("code > $1", "p9999"), [] as [String; 0]);
            let before = read("code <= $1", "p1002");
            assert_eq!(before, read("$1 >= code", "p1002"));
            let null = [crate::SQLParam::Scalar(Value::Null)];
            for predicate in [
                "code > $1",
                "$1 <= code",
                "code BETWEEN $1 AND 'z'",
                "code > $1 AND code <= 'z'",
                "NOT (code > $1)",
            ] {
                let query = format!("SELECT code FROM parcels WHERE {predicate} LIMIT 9");
                assert!(db.sql(&query, &null).unwrap().rows.is_empty(), "{query}");
            }
            let union = db
                .sql(
                    "SELECT code FROM parcels WHERE code > $1 OR code = 'p1002' LIMIT 9",
                    &null,
                )
                .unwrap();
            assert_eq!(union.rows.len(), 2);
            assert!(union
                .rows
                .iter()
                .all(|row| row["code"] == Value::Str("p1002".into())));
            (after, before)
        },
    );
    assert_eq!(initial.0, ["p1095/d", "p1095/s", "p1096/d", "p1096/s"]);
    assert_eq!(changed.0, ["p1095/d", "p1096/s", "p1097/d", "p1098/s"]);
    assert_eq!(initial.1, ["p1001/d", "p1001/s", "p1002/d", "p1002/s"]);
    assert_eq!(initial.1, changed.1);
}

fn parcel_keys(db: &Engine, condition: &str, bound: &str) -> Vec<String> {
    let params = [crate::SQLParam::Scalar(Value::Str(bound.into()))];
    let query = format!("SELECT code, part FROM parcels WHERE {condition} LIMIT 9");
    let plan = db
        .sql(
            &format!("EXPLAIN (ANALYZE, TIMING OFF, COSTS OFF, FORMAT JSON) {query}"),
            &params,
        )
        .unwrap();
    let Some(Value::Json(text)) = plan.value_at(0, 0) else {
        panic!("expected JSON plan for {query}")
    };
    let doc: serde_json::Value = serde_json::from_str(text).unwrap();
    let root = &doc[0]["Plan"];
    let scan = &root["Plans"][0];
    assert_eq!(root["Node Type"], "Limit", "{query}: {doc}");
    assert_eq!(scan["Node Type"], "Index Only Scan", "{query}: {doc}");
    assert_eq!(scan["Index Name"], "parcels_pkey", "{query}: {doc}");
    let reads = doc[0]["Node Executions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["Node Type"] == "Relation Scan")
        .unwrap_or_else(|| panic!("missing scan for {query}: {doc}"));
    let projected = reads["Index-only Rows"].as_u64().unwrap();
    let fetched = reads["Heap Fetches"].as_u64().unwrap();
    let fields = crate::tests::held_fields(db, "parcels");
    let resident = ["code", "part"]
        .iter()
        .all(|key| fields.iter().any(|(name, _)| name == key));
    let mut rows: Vec<_> = db
        .sql(&query, &params)
        .unwrap()
        .rows
        .iter()
        .map(|row| {
            let (Value::Str(code), Value::Str(part)) = (&row["code"], &row["part"]) else {
                panic!("expected composite text key")
            };
            format!("{code}/{part}")
        })
        .collect();
    // The leading key can be available while the second key is cold.
    // In either case the scan must stop at the requested prefix.
    let count = u64::try_from(rows.len()).unwrap();
    let expected = if resident { (count, 0) } else { (0, count) };
    assert_eq!((projected, fetched), expected, "{query}: {fields:?} {doc}");
    rows.sort();
    assert!(rows.windows(2).all(|pair| pair[0] != pair[1]));
    rows
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn heap_replacement_retires_the_sample_and_rollback_preserves_it(#[case] provider: Provider) {
    let observe = |db: &Engine| {
        let result = db.sql("SELECT relpages, reltuples::bigint AS rows, relallvisible FROM pg_class WHERE relname='shipments'", &[]).unwrap();
        let [row] = result.rows.as_slice() else {
            panic!("missing heap estimate")
        };
        ["relpages", "rows", "relallvisible"].map(|key| {
            let Value::Int(value) = row[key] else {
                panic!("invalid {key} in {row:?}")
            };
            value
        })
    };
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE shipments(id integer PRIMARY KEY, payload text) WITH (autovacuum_enabled=false);
                INSERT INTO shipments SELECT g, repeat('a',600) FROM generate_series(1,12) AS x(g);
                ANALYZE shipments", &[]).unwrap();
            assert_eq!(observe(db), [1, 12, 0]);
            db.sql(
                "UPDATE shipments SET payload=repeat('b',600) WHERE id=4; ANALYZE shipments",
                &[],
            )
            .unwrap();
            assert_eq!(observe(db), [2, 12, 0]);
            db.sql("VACUUM shipments", &[]).unwrap();
        },
        |db| {
            db.sql("VACUUM FULL shipments", &[]).unwrap();
            assert_eq!(observe(db), [1, 12, 0]);
            db.sql("BEGIN; TRUNCATE shipments; ROLLBACK", &[]).unwrap();
            assert_eq!(observe(db), [1, 12, 0]);
            db.sql("TRUNCATE shipments", &[]).unwrap();
            assert_eq!(observe(db), [0, -1, 0]);
            db.sql("ANALYZE shipments", &[]).unwrap();
            assert_eq!(observe(db), [0, 0, 0]);
            db.sql(
                "INSERT INTO shipments VALUES(1,'a'); ANALYZE shipments",
                &[],
            )
            .unwrap();
        },
        observe,
    );
    assert_eq!(initial, [2, 12, 2]);
    assert_eq!(changed, [1, 1, 0]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn index_growth_and_rebuild_follow_the_restored_physical_owner(#[case] provider: Provider) {
    let observe = |db: &Engine| {
        let pages = index_pages(db);
        let plan = parcel_plan(
            db,
            "SELECT p.route FROM public.parcels AS p WHERE p.id='i77'",
        );
        (pages, plan)
    };
    let expanded = (
        Value::Int(5),
        ("Index Scan".to_owned(), 0.27, 8.29, 1.0, 163),
    );
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE parcels(id text PRIMARY KEY, route text NOT NULL) WITH (autovacuum_enabled=false);
                INSERT INTO parcels SELECT 'i'||i,'r'||i FROM generate_series(1,256) AS g(i)", &[]).unwrap();
            assert_eq!(index_pages(db), Value::Int(1));
            db.sql("ANALYZE parcels", &[]).unwrap();
        },
        |db| {
            db.sql(
                "UPDATE parcels SET route=repeat('long',40) WHERE id NOT IN ('i77','i111');
                DELETE FROM parcels WHERE id='i111';
                INSERT INTO parcels VALUES ('new',repeat('long',40));
                ANALYZE parcels",
                &[],
            )
            .unwrap();
            assert_eq!(observe(db), expanded);
            db.sql("BEGIN; REINDEX INDEX parcels_pkey; ANALYZE parcels", &[])
                .unwrap();
            let rebuilt = (
                Value::Int(2),
                ("Index Scan".to_owned(), 0.14, 8.16, 1.0, 163),
            );
            assert_eq!(observe(db), rebuilt);
            db.sql(
                "SAVEPOINT before_second; REINDEX INDEX parcels_pkey; ANALYZE parcels",
                &[],
            )
            .unwrap();
            assert_eq!(observe(db), rebuilt);
            db.sql("ROLLBACK TO before_second", &[]).unwrap();
            assert_eq!(observe(db), rebuilt);
            db.sql("ROLLBACK", &[]).unwrap();
            assert_eq!(observe(db), expanded);
            db.sql("VACUUM (ANALYZE) parcels", &[]).unwrap();
        },
        observe,
    );
    assert_eq!(
        initial,
        (Value::Int(2), ("Seq Scan".to_owned(), 0.0, 5.2, 1.0, 4))
    );
    assert_eq!(changed, expanded);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn vacuum_visibility_changes_only_the_restored_covering_scan(#[case] provider: Provider) {
    let visible = |db: &Engine, name: &str| {
        let result = db
            .sql(
                "SELECT relpages, relallvisible FROM pg_class WHERE relname=$1",
                &[crate::SQLParam::Scalar(Value::Str(name.to_owned()))],
            )
            .unwrap();
        let [row] = result.rows.as_slice() else {
            panic!("relation {name}");
        };
        (row["relpages"].clone(), row["relallvisible"].clone())
    };
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE visibility_probe(id integer PRIMARY KEY, msg text NOT NULL) WITH (autovacuum_enabled=false); INSERT INTO visibility_probe SELECT g,repeat('long',150) FROM generate_series(1,96) x(g); ANALYZE visibility_probe;
                CREATE TABLE packages(id integer PRIMARY KEY) WITH (autovacuum_enabled=false);
                INSERT INTO packages VALUES(1),(2),(3)", &[]).unwrap();
            db.sql("VACUUM packages", &[]).unwrap();
            db.sql("ANALYZE packages", &[]).unwrap();
        },
        |db| {
            db.sql("VACUUM (ANALYZE) visibility_probe", &[]).unwrap();
            db.sql("UPDATE packages SET id=4 WHERE id=3", &[]).unwrap();
            assert_eq!(visible(db, "packages"), (Value::Int(1), Value::Int(1)));
            db.sql("ANALYZE packages", &[]).unwrap();
            assert_eq!(visible(db, "packages"), (Value::Int(1), Value::Int(0)));
            db.sql("VACUUM (INDEX_CLEANUP ON) packages", &[]).unwrap();
            assert_eq!(visible(db, "packages"), (Value::Int(1), Value::Int(1)));
            db.sql("DELETE FROM packages WHERE id=1", &[]).unwrap();
            db.sql("INSERT INTO packages VALUES(5)", &[]).unwrap();
            db.sql("VACUUM (INDEX_CLEANUP OFF) packages", &[]).unwrap();
        },
        |db| {
            let distinct = "SELECT DISTINCT id FROM visibility_probe WHERE id>48";
            let plan = explain_parcels(db, distinct, true);
            let limited = db
                .sql(
                    "SELECT DISTINCT id FROM visibility_probe WHERE id>48 LIMIT 3",
                    &[],
                )
                .unwrap();
            assert_eq!(limited.rows.len(), 3);
            for (position, row) in limited.rows.iter().enumerate() {
                assert!(matches!(row["id"], Value::Int(49..=96)));
                assert!(!limited.rows[..position].contains(row));
            }
            let paths = ["id>72", "76<id", "id>48 LIMIT 3"].map(|condition| {
                explain_parcels(
                    db,
                    &format!("SELECT DISTINCT id FROM visibility_probe WHERE {condition}"),
                    true,
                )
            });
            let mut keys = db
                .sql(distinct, &[])
                .unwrap()
                .rows
                .into_iter()
                .map(|row| match row["id"] {
                    Value::Int(value) => value,
                    ref other => panic!("unexpected projected key {other:?}"),
                })
                .collect::<Vec<_>>();
            keys.sort_unstable();
            assert_eq!(keys, (49..=96).collect::<Vec<_>>());
            (
                visible(db, "visibility_probe"),
                visible(db, "packages"),
                parcel_plan(db, "SELECT id FROM visibility_probe WHERE id=42"),
                parcel_plan(db, "SELECT msg FROM visibility_probe WHERE id=42"),
                db.sql("SELECT id FROM packages ORDER BY id", &[])
                    .unwrap()
                    .rows,
                plan,
                paths,
            )
        },
    );
    assert_eq!(initial.0, (Value::Int(8), Value::Int(0)));
    assert_eq!(changed.0, (Value::Int(8), Value::Int(8)));
    assert_eq!(initial.1, (Value::Int(1), Value::Int(1)));
    assert_eq!(changed.1, (Value::Int(1), Value::Int(0)));
    assert_ne!(initial.4, changed.4);
    assert_eq!(initial.2, ("Index Only Scan".into(), 0.14, 8.16, 1.0, 4));
    assert_eq!(changed.2, ("Index Only Scan".into(), 0.14, 4.16, 1.0, 4));
    assert_eq!(initial.3, ("Index Scan".into(), 0.14, 8.16, 1.0, 604));
    assert_eq!(changed.3, initial.3);
    // PostgreSQL 18.4, before and after VACUUM makes the index-only path cheaper.
    assert_eq!(initial.5["Strategy"], "Hashed", "{}", initial.5);
    assert_eq!(initial.5["Plans"][0]["Node Type"], "Seq Scan");
    assert_eq!(changed.5["Node Type"], "Unique", "{}", changed.5);
    assert_eq!(changed.5["Plans"][0]["Node Type"], "Index Only Scan");
    assert_eq!(changed.5["Startup Cost"].as_f64(), Some(0.14));
    assert_eq!(changed.5["Total Cost"].as_f64(), Some(9.12));
    // On the same heap a small change of bound crosses the DISTINCT cost
    // boundary. LIMIT also makes the index's earlier first row useful.
    let [hashed, adjacent, limited] = &initial.6;
    assert_eq!(hashed["Strategy"], "Hashed", "{hashed}");
    assert_eq!(hashed["Total Cost"].as_f64(), Some(9.5));
    assert_eq!(adjacent["Node Type"], "Unique", "{adjacent}");
    assert_eq!(adjacent["Total Cost"].as_f64(), Some(9.54));
    assert_eq!(limited["Plans"][0]["Node Type"], "Unique", "{limited}");
    assert_eq!(limited["Total Cost"].as_f64(), Some(1.18));
    assert_eq!(limited["Plan Rows"].as_f64(), Some(3.0));
    assert_eq!(limited["Plans"][0]["Plan Rows"].as_f64(), Some(49.0));
}

fn index_pages(db: &Engine) -> Value {
    db.sql(
        "SELECT relpages FROM pg_class WHERE oid='public.parcels_pkey'::regclass",
        &[],
    )
    .unwrap()
    .value_at(0, 0)
    .unwrap()
    .clone()
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn unsampled_index_growth_restores_the_same_split_boundary(#[case] provider: Provider) {
    // PostgreSQL 18.4 splits this leaf on its 59th distinct 125-byte key.
    // The published metapage count stays unchanged until ANALYZE.
    let observe = |db: &Engine| {
        assert_eq!(index_pages(db), Value::Int(1));
        parcel_plan(
            db,
            "SELECT route FROM parcels WHERE id=repeat('k',120)||'00001'",
        )
    };
    let single = ("Index Scan".to_owned(), 0.15, 8.17, 1.0, 4);
    let split = ("Index Scan".to_owned(), 0.28, 8.29, 1.0, 4);
    let add = "INSERT INTO parcels VALUES (repeat('k',120)||'00059',59)";
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE parcels(id text PRIMARY KEY, route int) WITH (autovacuum_enabled=false);
                INSERT INTO parcels SELECT repeat('k',120)||lpad(i::text,5,'0'),i FROM generate_series(1,58) g(i)",&[]).unwrap();
        },
        |db| {
            db.sql("BEGIN; SAVEPOINT before_split", &[]).unwrap();
            db.sql(add, &[]).unwrap();
            assert_eq!(observe(db), split);
            db.sql("ROLLBACK TO before_split", &[]).unwrap();
            assert_eq!(observe(db), single);
            db.sql(add, &[]).unwrap();
            db.sql("COMMIT", &[]).unwrap();
        },
        observe,
    );
    assert_eq!(initial, single);
    assert_eq!(changed, split);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn join_stars_keep_logical_range_order_after_analyze_and_restore(#[case] provider: Provider) {
    compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE SCHEMA alt;
                 CREATE TABLE public.t(i int) WITH (autovacuum_enabled=false);
                 CREATE TABLE alt.t(i int) WITH (autovacuum_enabled=false);
                 INSERT INTO public.t VALUES (1);
                 INSERT INTO alt.t VALUES (2)",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql("ANALYZE alt.t", &[]).unwrap();
        },
        |db| {
            for (sql, expected) in [
                ("SELECT * FROM public.t, alt.t FOR UPDATE OF t", &[1, 2][..]),
                ("SELECT * FROM alt.t, public.t", &[2, 1]),
                ("SELECT * FROM public.t a CROSS JOIN alt.t b", &[1, 2]),
                ("SELECT a.i, *, b.i FROM public.t a, alt.t b", &[1, 1, 2, 2]),
                ("SELECT b.*, a.* FROM public.t a, alt.t b", &[2, 1]),
            ] {
                let result = db.sql(sql, &[]).unwrap();
                assert_eq!(result.columns, vec!["i"; expected.len()], "{sql}");
                let row = expected.iter().copied().map(Value::Int).collect::<Vec<_>>();
                assert_eq!(result.positional_rows, Some(vec![row]), "{sql}");
            }
        },
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_statistics_and_keys_select_the_same_join_inputs(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE links(id text PRIMARY KEY, ref text) WITH (autovacuum_enabled=false);
                 CREATE TABLE items(id text PRIMARY KEY, payload text) WITH (autovacuum_enabled=false);
                 INSERT INTO links VALUES ('stable','a'),('moved','b'),('lost','c'),('empty',NULL);
                 INSERT INTO items VALUES ('a','base'),('b','old'),('c','gone');
                 CREATE VIEW matches AS SELECT i.payload FROM items AS i WHERE i.id IN (SELECT l.ref FROM links AS l WHERE l.id='moved')",
                &[]).unwrap();
        },
        |db| {
            db.sql(
                "DELETE FROM items WHERE id='c';
                 INSERT INTO items VALUES ('d','new');
                 UPDATE links SET ref='d' WHERE id='moved';
                 ANALYZE items; ANALYZE links",
                &[],
            )
            .unwrap();
        },
        |db| {
            let plans=["SELECT i.payload FROM links AS l JOIN items AS i ON l.ref=i.id WHERE l.id='moved'",
                "SELECT i.payload FROM items AS i WHERE i.id IN (SELECT l.ref FROM links AS l WHERE l.id='moved')",
                "SELECT i.payload FROM links AS l LEFT JOIN items AS i ON l.ref=i.id WHERE l.id='lost'"]
                .map(|query| {
                    let mut plan=explain_parcels(db,query,true);
                    plan.as_object_mut().unwrap().remove("UQA Plan");
                    plan
                });
            let payload = |sql: &str| db.sql(sql, &[]).unwrap().value_at(0, 0).cloned();
            let values=["stable","moved","lost","empty"].map(|name|payload(&format!(
                "SELECT i.payload FROM links l LEFT JOIN items i ON l.ref=i.id WHERE l.id='{name}'")));
            (plans, values, payload("SELECT payload FROM matches"))
        },
    );
    for (plans, values, view) in [&initial, &changed] {
        assert_eq!(values[0], Some(Value::Str("base".into())));
        assert_eq!(&values[1], view);
        assert_eq!(values[3], Some(Value::Null));
        assert_eq!(plans[0], plans[1]);
    }
    assert_eq!(initial.0[0]["Node Type"], "Nested Loop");
    assert_eq!(initial.0[0]["Plans"][1]["Index Name"], "items_pkey");
    assert_eq!(initial.1[1], Some(Value::Str("old".into())));
    assert_eq!(initial.1[2], Some(Value::Str("gone".into())));
    for plan in &changed.0 {
        assert_eq!(plan["Node Type"], "Nested Loop", "{plan}");
        assert_eq!(plan["Plans"][1]["Relation Name"], "items");
        assert_eq!(plan["Plans"][1]["Node Type"], "Seq Scan");
        assert_eq!(plan["Total Cost"], 2.12);
    }
    assert_eq!(changed.0[0]["Join Filter"], "(i.id = l.ref)");
    assert_eq!(changed.0[2]["Join Type"], "Left");
    assert_eq!(changed.0[2]["Join Filter"], "(l.ref = i.id)");
    assert_eq!(changed.1[1], Some(Value::Str("new".into())));
    assert_eq!(changed.1[2], Some(Value::Null));
}

mod merge;
mod scanned_filters;
