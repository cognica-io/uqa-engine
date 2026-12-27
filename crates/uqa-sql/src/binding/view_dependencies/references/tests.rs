//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::plan::UnifiedPlan;
use uqa_core::{memory::MemoryBudget, CancellationToken};

fn plan(sql: &str) -> UnifiedPlan {
    UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0))
}

fn references(sql: &str) -> Vec<(String, bool)> {
    let plan = plan(sql);
    let memory = MemoryBudget::new(64 << 10);
    let cancellation = CancellationToken::new();
    let control = ProductionControl::new(&memory, &cancellation, &cancellation);
    let mut references = Vec::new();
    visit_stored_plan_relation_references((&plan).into(), &control, &mut |name, descendants| {
        references.push((name.to_owned(), descendants));
        Ok(())
    })
    .unwrap();
    assert_eq!(memory.used(), 0);
    references.sort();
    references
}

#[test]
fn stored_relations_preserve_nonrecursive_cte_visibility() {
    assert_eq!(
        references(
            "WITH a AS (SELECT * FROM a), b AS (SELECT * FROM a JOIN c USING(id)), c AS (SELECT * FROM public.items) SELECT * FROM b JOIN c USING(id)"
        ),
        vec![
            ("a".into(), true),
            ("c".into(), true),
            ("public.items".into(), true)
        ]
    );
}

#[test]
fn stored_relations_preserve_recursive_siblings_and_qualified_names() {
    assert_eq!(
        references(
            "WITH RECURSIVE a AS (SELECT * FROM b), b AS (SELECT * FROM public.a) SELECT * FROM a"
        ),
        vec![("public.a".into(), true)]
    );
    assert_eq!(
        references(
            "WITH \"A\" AS (SELECT * FROM public.items) SELECT * FROM \"A\" JOIN public.\"A\" USING(id)"
        ),
        vec![("public.\"A\"".into(), true), ("public.items".into(), true)]
    );
}

#[test]
fn stored_relations_restore_outer_scope_after_nested_shadowing() {
    assert_eq!(
        references(
            "WITH a AS (SELECT * FROM public.items) SELECT * FROM (WITH a AS (SELECT * FROM a) SELECT * FROM a) nested JOIN a USING(id) JOIN (SELECT * FROM outside) second USING(id)"
        ),
        vec![("outside".into(), true), ("public.items".into(), true)]
    );
    assert_eq!(
        references(
            "SELECT * FROM (WITH a AS (SELECT * FROM public.items) SELECT * FROM a) nested JOIN a USING(id)"
        ),
        vec![("a".into(), true), ("public.items".into(), true)]
    );
}

#[test]
fn stored_relations_visit_mutation_targets_and_scalar_query_children() {
    assert_eq!(
        references(
            "WITH moved AS (DELETE FROM ONLY public.items RETURNING *) INSERT INTO public.saved SELECT * FROM moved"
        ),
        vec![
            ("public.items".into(), false),
            ("public.saved".into(), true)
        ]
    );
    assert_eq!(
        references(
            "WITH items AS (SELECT id FROM public.other) UPDATE ONLY items SET id=(SELECT id FROM public.next) FROM items s WHERE items.id=s.id"
        ),
        vec![
            ("items".into(), false),
            ("public.next".into(), true),
            ("public.other".into(), true)
        ]
    );
}

#[test]
fn stored_relations_visit_operator_inputs_despite_cte_name_collisions() {
    assert_eq!(
        references(
            "WITH items AS (SELECT * FROM public.other) SELECT * FROM text_similarity_join(items, body, items, body, 0.5)"
        ),
        vec![
            ("items".into(), false),
            ("items".into(), false),
            ("public.other".into(), true)
        ]
    );
}

#[test]
fn stored_relations_retire_workspace_on_callback_quota_and_cancellation_errors() {
    let plan = plan("WITH a AS (SELECT * FROM public.items) SELECT * FROM a");
    let memory = MemoryBudget::new(64 << 10);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&memory, &original, &invoking);
    let error = visit_stored_plan_relation_references((&plan).into(), &control, &mut |_, _| {
        Err(SQLError::Internal("reference rejected".into()))
    })
    .unwrap_err();
    assert!(error.to_string().contains("reference rejected"));
    assert_eq!(memory.used(), 0);
    let empty = MemoryBudget::new(0);
    let denied = ProductionControl::new(&empty, &original, &invoking);
    assert!(
        visit_stored_plan_relation_references((&plan).into(), &denied, &mut |_, _| Ok(())).is_err()
    );
    assert_eq!(empty.used(), 0);
    invoking.cancel();
    assert!(
        visit_stored_plan_relation_references((&plan).into(), &control, &mut |_, _| panic!(
            "cancelled input must not visit"
        ))
        .is_err()
    );
    let active = CancellationToken::new();
    original.cancel();
    let control = ProductionControl::new(&memory, &original, &active);
    assert!(
        visit_stored_plan_relation_references((&plan).into(), &control, &mut |_, _| panic!(
            "cancelled owner must not visit"
        ))
        .is_err()
    );
    assert_eq!(memory.used(), 0);
}

#[test]
fn stored_relations_borrow_large_payloads_and_reject_unsupported_commands() {
    let payload = "x".repeat(1 << 20);
    let plan = plan(&format!("SELECT '{payload}' FROM public.items"));
    let memory = MemoryBudget::new(4096);
    let cancellation = CancellationToken::new();
    let control = ProductionControl::new(&memory, &cancellation, &cancellation);
    let mut visits = 0;
    let allocation = allocation_counter::measure(|| {
        visit_stored_plan_relation_references((&plan).into(), &control, &mut |name, _| {
            assert_eq!(name, "public.items");
            visits += 1;
            Ok(())
        })
        .unwrap();
    });
    assert_eq!(visits, 1);
    assert!(allocation.bytes_total < 4096, "{allocation:?}");
    assert_eq!(memory.used(), 0);
    let command = UnifiedPlan::lower(crate::compile("DROP TABLE public.items").unwrap().remove(0));
    assert!(
        visit_stored_plan_relation_references((&command).into(), &control, &mut |_, _| Ok(()))
            .is_err()
    );
}

#[test]
fn runtime_calls_keep_placement_and_ignore_selected_builtins() {
    use crate::ast::FunctionBinding;
    use StoredFunctionSite::{Expression, From, Window};

    let mut stored = plan("WITH q AS (SELECT source_scalar(1) AS n) SELECT fixed(n), window_total(n) OVER () FROM q CROSS JOIN ROWS FROM(rows_a(outer_scalar(1)), rows_b())");
    stored.rewrite_scalar_expressions(&mut |expression| {
        if let crate::ScalarExpr::Func { name, binding, .. } = expression {
            if name == "fixed" {
                *binding = Some(
                    FunctionBinding::builtin_by_name_with_control(
                        "fixed",
                        None,
                        &ProductionControl::uncontrolled(),
                    )
                    .unwrap()
                    .into_uncontrolled()
                    .unwrap(),
                );
            }
        }
    });
    let crate::plan::UnifiedPlan::Query(query) = &stored else {
        unreachable!()
    };
    let mut json = serde_json::to_value(query).unwrap();
    let raw = &mut json["root"]["QueryBlock"]["projections"][0]["expr"]["Func"]["args"][0];
    assert!(raw.is_object());
    *raw = serde_json::json!({"Literal":{"Func":{"name":"not_a_function","args":[]}}});
    let wire = serde_json::to_vec(&json).unwrap();
    let memory = MemoryBudget::new(512 << 10);
    let cancel = CancellationToken::new();
    let owned = memory.clone();
    let original = cancel.clone();
    let mut decoder = uqa_core::image_io::ImageDecoder::<_, SQLError>::new(
        &memory,
        &cancel,
        move |mut reader| async move {
            let mut work = reader.input();
            let control = ProductionControl::new(&owned, &original, work.cancellation);
            let mut calls = Vec::new();
            super::super::visit_stored_query_json_runtime_calls(
                &wire,
                &control,
                &mut work,
                &mut |name, site| {
                    calls.push((name.to_owned(), site));
                    Ok(())
                },
            )
            .await?;
            Ok(calls)
        },
    )
    .unwrap();
    let mut windows = 0;
    let mut projected = loop {
        windows += 1;
        if let Some(calls) = decoder
            .advance(
                &mut std::io::empty(),
                uqa_core::image_io::ImageDecodeWindow {
                    bytes: 16,
                    steps: 4,
                },
            )
            .unwrap()
        {
            break calls;
        }
    };
    assert!(windows > 20);
    projected.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(memory.used(), 0);
    let mut found = Vec::new();
    visit_stored_runtime_calls(
        (&stored).into(),
        &ProductionControl::uncontrolled(),
        &mut |name, site| {
            found.push((name.to_owned(), site));
            Ok(())
        },
    )
    .unwrap();
    found.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(found, projected);
    assert_eq!(
        found,
        [
            ("outer_scalar".into(), Expression),
            ("rows_a".into(), From),
            ("rows_b".into(), From),
            ("source_scalar".into(), Expression),
            ("window_total".into(), Window),
        ]
    );
}

#[test]
fn lexical_lock_scopes_borrow_names_and_admit_only_new_nodes() {
    let name = "x".repeat(4 << 20);
    let budget = MemoryBudget::new(128 << 10);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&budget, &original, &invoking);
    let UnifiedPlan::Query(inner) = plan(r#"WITH "a""b" AS (SELECT 1) SELECT 1"#) else {
        panic!("query")
    };
    let mut work = Work {
        pending: ProductionSmallVec::new(control),
        visible: ProductionMap::new(control),
        control,
    };
    let allocation = allocation_counter::measure(|| work.add(&name).unwrap());
    assert!(allocation.bytes_total < 1024, "{allocation:?}");
    assert_eq!(allocation.bytes_current, budget.used() as i64);
    let baseline = budget.used();
    let inherited = RelationName::decoded(&name);
    assert_eq!(work.visible.get(&inherited), Some(&1));
    work.add(&inner.ctes[0].name).unwrap();
    let reference = RelationIdentity::borrowed_reference("\"a\"\"b\"").unwrap();
    assert_eq!(work.visible.get(&reference.name), Some(&1));
    assert_eq!(work.visible.get(&inherited), Some(&1));
    let occupied = budget.reserve(budget.available()).unwrap();
    assert_eq!(work.add("rejected").unwrap_err().sqlstate(), Some("53200"));
    assert!(work
        .visible
        .get(&RelationName::decoded("rejected"))
        .is_none());
    drop(occupied);
    for cancellation in [&original, &invoking] {
        cancellation.cancel();
        assert_eq!(work.add("cancelled").unwrap_err().sqlstate(), Some("57014"));
        assert!(work
            .visible
            .get(&RelationName::decoded("cancelled"))
            .is_none());
        cancellation.reset();
    }
    crate::catalog::work::inline(work.leave(&inner.ctes, &mut ())).unwrap();
    assert!(work.visible.get(&reference.name).is_none());
    assert_eq!(work.visible.get(&inherited), Some(&1));
    assert_eq!(budget.used(), baseline);
    drop(work);
    assert_eq!(budget.used(), 0);
}

#[test]
fn locks_preserve_source_order_and_share_the_cte_namespace() {
    let mut transition_names = BindingNameSet::new();
    transition_names.insert("changed".to_owned());
    for (sql,expected) in [
        (
            "WITH RECURSIVE earlier AS (SELECT * FROM later), later AS (SELECT * FROM public.later)
             SELECT (SELECT x FROM scalar_left), (SELECT y FROM scalar_right)
             FROM earlier JOIN changed ON true JOIN public.changed ON true",
            vec!["public.later", "public.changed", "scalar_left", "scalar_right"],
        ),
        (
            "WITH visible AS (SELECT * FROM later), later AS (SELECT * FROM public.visible)
             SELECT * FROM visible UNION ALL SELECT * FROM other",
            vec!["later","public.visible","other"],
        ),
        (
            "SELECT * FROM (WITH inner_name AS (SELECT * FROM first_source) SELECT * FROM inner_name) x
             CROSS JOIN inner_name CROSS JOIN final_source",
            vec!["first_source","inner_name","final_source"],
        ),
    ] {
        let statement = plan(sql);
        let mut names = Vec::new();
        visit_relation_lock_inputs((&statement).into(), &transition_names, &ProductionControl::uncontrolled(), &mut |input, authority| {
            let RelationInput::Table { name, .. } = input else { panic!("expected table") };
            assert!(!authority.is_target);
            names.push(name);
            Ok(())
        }).unwrap();
        assert_eq!(names,expected, "{sql}");
    }
}

#[test]
fn lock_targets_precede_ctes_and_keep_distinct_binding_modes() {
    let mut statement = plan("WITH moved AS (DELETE FROM ONLY public.items RETURNING *) INSERT INTO public.saved SELECT * FROM moved CROSS JOIN public.other");
    let UnifiedPlan::Command(command) = &mut statement else {
        panic!("mutation")
    };
    let CommandPlan::Insert(insert) = command.as_mut() else {
        panic!("insert")
    };
    insert.target_relation_bound = true;
    let mut names = Vec::new();
    visit_relation_lock_inputs(
        (&statement).into(),
        &BindingNameSet::new(),
        &ProductionControl::uncontrolled(),
        &mut |input, authority| {
            let RelationInput::Table {
                name,
                include_descendants,
            } = input
            else {
                panic!("expected table")
            };
            names.push((
                name,
                authority.is_target,
                authority.bound,
                include_descendants,
            ));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        names,
        [
            ("public.saved", true, true, false),
            ("public.items", true, false, false),
            ("public.other", false, false, true),
        ]
    );
}

#[test]
fn operator_join_lock_inputs_retain_their_pair_and_stop_before_later_tables() {
    let statement = plan("WITH items AS (SELECT 1) SELECT * FROM text_similarity_join(items, body, items, body, 0.5) CROSS JOIN later");
    let error = visit_relation_lock_inputs(
        (&statement).into(),
        &BindingNameSet::new(),
        &ProductionControl::uncontrolled(),
        &mut |input, authority| {
            let RelationInput::OperatorJoin(relations) = input else {
                panic!("unexpected table")
            };
            assert!(!authority.bound && !authority.is_target);
            assert_eq!(relations.left, "items");
            assert_eq!(relations.right, "items");
            Err(SQLError::Internal("stop".into()))
        },
    )
    .unwrap_err();
    assert!(matches!(error,SQLError::Internal(message) if message=="stop"));
}
