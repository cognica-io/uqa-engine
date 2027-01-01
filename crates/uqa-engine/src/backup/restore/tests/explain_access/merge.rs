//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{compare_full_and_incremental_restores, explain_json, Engine, Provider, Value};

fn create_inputs(db: &Engine) {
    db.sql(
        "CREATE TABLE links(id text PRIMARY KEY, ref text) WITH (autovacuum_enabled=false);
         CREATE TABLE items(id text PRIMARY KEY, payload text) WITH (autovacuum_enabled=false);
         INSERT INTO links VALUES ('stable','a'),('moved','b'),('lost','c'),('empty',NULL);
         INSERT INTO items SELECT chr(96 + i), 'x' FROM generate_series(1,24) g(i) ORDER BY i DESC;
         ANALYZE links; ANALYZE items",
        &[],
    )
    .unwrap();
}

// PostgreSQL 18.4 advances the unique outer index before requesting another
// input from the Sort. Descending insertion separates index from heap order.
#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_merge_inputs_stop_at_the_successor_key(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        create_inputs,
        |db| {
            db.sql(
                "DELETE FROM items WHERE id='c';
                 INSERT INTO items VALUES ('z','n');
                 UPDATE links SET ref='d' WHERE id='moved';
                 ANALYZE links; ANALYZE items",
                &[],
            )
            .unwrap();
        },
        |db| {
            ["stable", "moved", "lost", "empty", "absent"].map(|key| {
                let query=format!("SELECT i.payload FROM links l LEFT JOIN items i ON i.id=l.ref WHERE l.id='{key}'");
                let plan=explain_json(db,&query,"ANALYZE, TIMING OFF");
                assert_eq!(plan["Node Type"], "Merge Join", "{plan}");
                assert_eq!(plan["Join Type"], "Right");
                assert_eq!(plan["Inner Unique"],true);
                assert_eq!(plan["Merge Cond"],"(i.id = l.ref)");
                assert_eq!(plan["Startup Cost"],1.20);
                assert_eq!(plan["Total Cost"],2.25);
                let index=&plan["Plans"][0];
                let sorted=&plan["Plans"][1];
                assert_eq!(index["Node Type"],"Index Scan");
                assert_eq!(index["Index Name"],"items_pkey");
                assert_eq!(index["Scan Direction"],"Forward");
                assert!(index.get("Index Cond").is_none());
                assert_eq!(sorted["Node Type"],"Sort");
                assert_eq!(sorted["Sort Method"],"heapsort");
                assert_eq!(sorted["Plans"][0]["Rows Removed by Filter"],4 - sorted["Actual Rows"].as_u64().unwrap());
                assert!(index.get("Rows Removed by Filter").is_none());
                assert_eq!(sorted["Sort Key"],serde_json::json!(["l.ref"]));
                assert_eq!(sorted["Plans"][0]["Node Type"],"Seq Scan");
                assert_eq!(sorted["Actual Rows"], sorted["Plans"][0]["Actual Rows"]);
                let values=db.sql(&query,&[]).unwrap();
                assert_eq!(sorted["Actual Rows"].as_u64(),Some(values.rows.len() as u64));
                (values.value_at(0,0).cloned(),index["Actual Rows"].as_u64().unwrap())
            })
        },
    );
    let hit = Some(Value::Str("x".into()));
    let null = Some(Value::Null);
    assert_eq!(
        initial,
        [
            (hit.clone(), 2),
            (hit.clone(), 3),
            (hit.clone(), 4),
            (null.clone(), 1),
            (None, 1)
        ]
    );
    assert_eq!(
        changed,
        [
            (hit.clone(), 2),
            (hit, 4),
            (null.clone(), 3),
            (null, 1),
            (None, 1)
        ]
    );
}

/// An index may retain its ordering after it loses uniqueness. Keep the
/// original selected plan across the catalog change and the restore.
#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn merge_plans_retain_all_matches_after_a_key_change(#[case] provider: Provider) {
    use uqa_sql::plan::{
        ExecutablePlanOptimizer, JoinExecutionStrategy, RelationalPlan, SourcePlan, UnifiedPlan,
    };
    let planner = Engine::new();
    create_inputs(&planner);
    let plans = ["JOIN", "LEFT JOIN"].map(|kind| {
        let sql = format!(
            "SELECT i.payload FROM links l {kind} items i ON i.id=l.ref WHERE l.id='moved'"
        );
        let input = UnifiedPlan::lower(uqa_sql::compile(&sql).unwrap().remove(0));
        let selected = planner.plan_for_execution(input, &[]).unwrap();
        let UnifiedPlan::Query(query) = selected.as_ref() else {
            panic!("expected a query")
        };
        let RelationalPlan::QueryBlock(block) = &query.root else {
            panic!("expected a query block")
        };
        assert!(
            matches!(
                block.from.as_ref(),
                Some(SourcePlan::Join {
                    strategy: JoinExecutionStrategy::Merge { .. },
                    ..
                })
            ),
            "{:?}",
            block.from
        );
        selected
    });
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        create_inputs,
        |db| {
            db.sql(
                "ALTER TABLE items DROP CONSTRAINT items_pkey;
                 CREATE INDEX items_order ON items(id);
                 INSERT INTO items VALUES ('b','second');
                 ANALYZE items",
                &[],
            )
            .unwrap();
        },
        |db| {
            plans.each_ref().map(|plan| {
                let out = uqa_execution::statement::compiled::execute_selected_plan(
                    &db.compiled_statement_context(),
                    plan,
                    &[],
                )
                .unwrap();
                let mut values = (0..out.rows.len())
                    .map(|i| {
                        let Some(Value::Str(value)) = out.value_at(i, 0) else {
                            panic!("expected item payload")
                        };
                        value.clone()
                    })
                    .collect::<Vec<_>>();
                values.sort_unstable();
                values
            })
        },
    );
    assert_eq!(initial, [["x"]; 2]);
    assert_eq!(changed, [["second", "x"]; 2]);
}
