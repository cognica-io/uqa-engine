//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::plan::{
    CommandScalarSlot, MutableExecutablePlan, QueryChildSlot, SourceChildSlot, SourceScalarSlot,
};

fn query(sql: &str) -> QueryPlan {
    let UnifiedPlan::Query(query) = UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0))
    else {
        panic!("query fixture");
    };
    *query
}

#[test]
fn caller_owned_local_scalar_edit_observes_cancellation_in_the_last_slot() {
    let storage = ProductionControl::uncontrolled();
    for sql in ["VALUES (1)", "SELECT * FROM generate_series(1,2)"] {
        for cancel_original in [false, true] {
            let mut input = query(sql);
            let budget = MemoryBudget::new(8192);
            let original = CancellationToken::new();
            let invoking = CancellationToken::new();
            let workspace = ProductionControl::new(&budget, &original, &invoking);
            let count = if matches!(input.root, RelationalPlan::Values { .. }) {
                1
            } else {
                2
            };
            let mut visited = 0;
            let final_slot = |value| {
                visited += 1;
                if visited == count {
                    if cancel_original {
                        original.cancel();
                    } else {
                        invoking.cancel();
                    }
                }
                Ok(value)
            };
            let error = match &mut input.root {
                RelationalPlan::QueryBlock(block) => {
                    block.from.as_mut().unwrap().edit_uncontrolled(|source| {
                        source.map_local_scalars(&storage, &workspace, final_slot)
                    })
                }
                _ => input.edit_uncontrolled(|query| {
                    query.map_local_scalars(&storage, &workspace, final_slot)
                }),
            }
            .unwrap_err();
            assert_eq!(visited, count);
            assert_eq!(error.sqlstate(), Some("57014"));
            assert_eq!(budget.used(), 0);
        }
    }
}

#[test]
fn child_query_edits_retain_parent_containers_and_release_selected_payloads() {
    let fixtures = [
        (
            "WITH child AS (SELECT ARRAY['discarded', 'kept']) SELECT 1",
            QueryChildSlot::CTE(0),
        ),
        (
            "SELECT ARRAY['discarded', 'kept'] UNION ALL SELECT ARRAY['other']",
            QueryChildSlot::Left,
        ),
        (
            "SELECT ARRAY['other'] UNION ALL SELECT ARRAY['discarded', 'kept']",
            QueryChildSlot::Right,
        ),
        (
            "SELECT (SELECT ARRAY['discarded', 'kept'])",
            QueryChildSlot::Subquery(0),
        ),
    ];
    for (sql, slot) in fixtures {
        for (text, nested) in [(sql.to_owned(), false), (format!("SELECT ({sql})"), true)] {
            let source = query(&text);
            let budget = MemoryBudget::new(4 * 1024 * 1024);
            let token = CancellationToken::new();
            let control = ProductionControl::new(&budget, &token, &token);
            let output = source.copy_for_rewrite(&control).unwrap();
            let before = budget.used();
            let mut changed = None;
            let allocation = allocation_counter::measure(|| {
                let edit = |query: MutableQueryPlan| {
                    query.map_query_child(slot, &control, |child| {
                        child.map_scalar(QueryScalarSlot::Projection(0), &control, |scalar| {
                            Ok(scalar.select_child(1))
                        })
                    })
                };
                changed = Some(
                    if nested {
                        output.map_query_child(QueryChildSlot::Subquery(0), &control, edit)
                    } else {
                        edit(output)
                    }
                    .unwrap(),
                );
            });
            let changed = changed.unwrap();
            assert_eq!(allocation.count_total, 0, "{text}");
            assert_eq!(
                before as i64 + allocation.bytes_current,
                budget.used() as i64,
                "{text}"
            );
            assert_eq!(changed.reserved_bytes(), budget.used());
            drop(changed);
            assert_eq!(budget.used(), 0);
        }
    }
}

#[test]
fn source_selection_and_attached_query_edits_transfer_only_surviving_constructor_owners() {
    let source = query("SELECT 1 FROM (VALUES (ARRAY['left', 'unused'])) l(v) CROSS JOIN (VALUES (ARRAY['right', 'retained'])) r(v)");
    let budget = MemoryBudget::new(4 * 1024 * 1024);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let output = source.copy_for_rewrite(&control).unwrap();
    let before = budget.used();
    let mut changed = None;
    let allocation = allocation_counter::measure(|| {
        changed = Some(
            output
                .map_source(&control, |source| {
                    source
                        .map_child(SourceChildSlot::Right, &control, |right| {
                            right.map_scalar(
                                SourceScalarSlot::Value { row: 0, column: 0 },
                                &control,
                                |scalar| Ok(scalar.select_child(1)),
                            )
                        })?
                        .select_child(SourceChildSlot::Right, &control)
                })
                .unwrap(),
        );
    });
    let changed = changed.unwrap();
    assert_eq!(allocation.count_total, 0);
    assert_eq!(
        before as i64 + allocation.bytes_current,
        budget.used() as i64
    );
    assert_eq!(changed.reserved_bytes(), budget.used());
    drop(changed);
    assert_eq!(budget.used(), 0);

    let source = query("SELECT 1 FROM (SELECT ARRAY['discarded', 'kept']) s(v)");
    let output = source.copy_for_rewrite(&control).unwrap();
    let output = output
        .map_source(&control, |source| {
            source.map_query(&control, |query| {
                query.map_scalar(QueryScalarSlot::Projection(0), &control, |scalar| {
                    Ok(scalar.select_child(1))
                })
            })
        })
        .unwrap();
    drop(output.finish(&control).unwrap());
    assert_eq!(budget.used(), 0);
}

#[test]
fn complete_command_copies_and_typed_scalar_edits_preserve_exact_live_storage() {
    let fixtures = [
        (
            "INSERT INTO t VALUES (ARRAY['discarded','kept'])",
            CommandScalarSlot::InsertValue { row: 0, column: 0 },
        ),
        (
            "UPDATE t SET a=ARRAY['discarded','kept']",
            CommandScalarSlot::Assignment(0),
        ),
        (
            "DELETE FROM t RETURNING ARRAY['discarded','kept']",
            CommandScalarSlot::Returning(0),
        ),
        (
            "CALL f(ARRAY['discarded','kept'])",
            CommandScalarSlot::CallArgument(0),
        ),
        (
            "EXECUTE p(ARRAY['discarded','kept'])",
            CommandScalarSlot::ExecuteParameter(0),
        ),
    ];
    for (sql, slot) in fixtures {
        let source = UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0));
        let budget = MemoryBudget::new(4 * 1024 * 1024);
        let token = CancellationToken::new();
        let control = ProductionControl::new(&budget, &token, &token);
        let mut copied = None;
        let allocation = allocation_counter::measure(|| {
            copied = Some(source.copy_for_rewrite(&control).unwrap());
        });
        let copied = copied.unwrap();
        assert_eq!(
            allocation.bytes_current as usize,
            copied.reserved_bytes(),
            "{sql}"
        );
        let MutableExecutablePlan::Command(command) = copied else {
            panic!("command");
        };
        let command = command
            .map_scalar(slot, &control, |scalar| Ok(scalar.select_child(1)))
            .unwrap();
        let output = MutableExecutablePlan::Command(command)
            .finish(&control)
            .unwrap();
        assert_eq!(output.reserved_bytes(), budget.used(), "{sql}");
        drop(output);
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn utility_query_bodies_keep_complete_owning_syntax_through_mutable_copy_and_freeze() {
    for sql in [
        "DECLARE c CURSOR FOR SELECT ARRAY['discarded','kept']",
        "CREATE TABLE t AS SELECT ARRAY['discarded','kept']",
    ] {
        let source = UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0));
        let budget = MemoryBudget::new(4 * 1024 * 1024);
        let token = CancellationToken::new();
        let control = ProductionControl::new(&budget, &token, &token);
        let MutableExecutablePlan::Command(command) = source.copy_for_rewrite(&control).unwrap()
        else {
            panic!("command");
        };
        let command = command
            .map_query_body(&control, |query| {
                query.map_scalar(QueryScalarSlot::Projection(0), &control, |scalar| {
                    Ok(scalar.select_child(1))
                })
            })
            .unwrap();
        let output = MutableExecutablePlan::Command(command)
            .finish(&control)
            .unwrap();
        assert_eq!(output.reserved_bytes(), budget.used());
        drop(output);
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn owned_query_arena_compaction_preserves_slots_and_releases_discarded_children() {
    let source = query("SELECT (SELECT 'discarded'), (SELECT 'kept')");
    let budget = MemoryBudget::new(4 * 1024 * 1024);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let copied = source
        .copy_for_rewrite(&control)
        .unwrap()
        .retain_projections(&control, |index, _| Ok(index == 1))
        .unwrap();
    let RelationalPlan::QueryBlock(block) = &copied.root else {
        panic!("query block");
    };
    let buffer = block.subqueries.as_ptr();
    let capacity = block.subqueries.capacity();
    let before = budget.used();
    let mut changed = None;
    let allocation = allocation_counter::measure(|| {
        changed = Some(copied.prune_subqueries(&control).unwrap());
    });
    let changed = changed.unwrap();
    let RelationalPlan::QueryBlock(block) = &changed.root else {
        panic!("query block");
    };
    assert_eq!(block.subqueries.as_ptr(), buffer);
    assert_eq!(block.subqueries.capacity(), capacity);
    assert_eq!(block.subqueries.len(), 1);
    assert_eq!(block.projections[0].expr, ScalarExpr::ScalarSubquery(0));
    assert_eq!(
        before as i64 + allocation.bytes_current,
        budget.used() as i64
    );
    assert_eq!(changed.reserved_bytes(), budget.used());
    drop(changed);
    assert_eq!(budget.used(), 0);
}

#[test]
fn caller_owned_subqueries_use_the_operation_allowance_for_remapping() {
    let storage = ProductionControl::uncontrolled();
    for (limit, cancel, expected) in [
        (0, false, Some("53200")),
        (0, true, Some("57014")),
        (4096, false, None),
    ] {
        let budget = MemoryBudget::new(limit);
        let token = CancellationToken::new();
        let work = ProductionControl::new(&budget, &token, &token);
        let query =
            MutableQueryPlan::uncontrolled(query("SELECT (SELECT 'discarded'), (SELECT 'kept')"))
                .retain_projections(&storage, |index, _| Ok(index == 1))
                .unwrap();
        let RelationalPlan::QueryBlock(block) = &query.root else {
            panic!("block")
        };
        let buffer = block.subqueries.as_ptr();
        if cancel {
            token.cancel();
        }
        let result = query.prune_subqueries_with_workspace(&storage, &work);
        if let Some(state) = expected {
            assert_eq!(result.unwrap_err().sqlstate(), Some(state));
        } else {
            let output = result.unwrap();
            let RelationalPlan::QueryBlock(block) = &output.root else {
                panic!("block")
            };
            assert_eq!(block.subqueries.as_ptr(), buffer);
            assert_eq!(block.subqueries.len(), 1);
            assert_eq!(block.projections[0].expr, ScalarExpr::ScalarSubquery(0));
            assert_eq!(output.reserved_bytes(), 0);
            assert!(budget.peak() > 0);
        }
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn owned_query_arena_rejection_destroys_the_private_query_and_keeps_sibling_allowances() {
    let source = query("SELECT (SELECT 'discarded'), (SELECT 'kept')");
    let budget = MemoryBudget::new(4 * 1024 * 1024);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let copied = source
        .copy_for_rewrite(&control)
        .unwrap()
        .retain_projections(&control, |index, _| Ok(index == 1))
        .unwrap();
    let sibling = budget.reserve(budget.available()).unwrap();
    assert_eq!(
        copied.prune_subqueries(&control).unwrap_err().sqlstate(),
        Some("53200")
    );
    assert_eq!(budget.used(), sibling.bytes());
    drop(sibling);
    assert_eq!(budget.used(), 0);
}

#[test]
fn root_input_edits_restore_set_branches_and_each_scalar_arena_in_order() {
    let mut input = query("SELECT (SELECT 1), (SELECT (SELECT 2)) UNION ALL SELECT 3, 4");
    let expected = serde_json::to_value(&input).unwrap();
    let budget = MemoryBudget::new(4 * 1024 * 1024);
    let token = CancellationToken::new();
    let work = ProductionControl::new(&budget, &token, &token);
    let mut entered = Vec::new();
    let mut completed = Vec::new();
    input
        .edit_uncontrolled(|query| {
            query.try_map_query_inputs(
                &ProductionControl::uncontrolled(),
                &work,
                |query, slot| {
                    entered.push(match slot {
                        None => "root",
                        Some(QueryChildSlot::Left) => "left",
                        Some(QueryChildSlot::Right) => "right",
                        Some(QueryChildSlot::Subquery(0)) => "first",
                        Some(QueryChildSlot::Subquery(1)) => "second",
                        _ => panic!("unexpected input"),
                    });
                    let inputs = query.root_inputs();
                    Ok((query, inputs))
                },
                |query| {
                    completed.push(query.scalar_subqueries().len());
                    Ok(query)
                },
            )
        })
        .unwrap();
    assert_eq!(
        entered,
        ["root", "left", "first", "second", "first", "right"]
    );
    assert_eq!(completed, [0, 0, 1, 2, 0, 0]);
    assert_eq!(serde_json::to_value(&input).unwrap(), expected);
    assert_eq!(budget.used(), 0);
}

#[test]
fn query_visitation_charges_and_releases_pending_parents_for_caller_owned_inputs() {
    for (limit, state) in [(0, "53200"), (4 * 1024 * 1024, "57014")] {
        let plan = MutableExecutablePlan::uncontrolled(UnifiedPlan::Query(Box::new(query(
            "SELECT (SELECT (SELECT 1)), (SELECT 2)",
        ))));
        let budget = MemoryBudget::new(limit);
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let work = ProductionControl::new(&budget, &original, &invoking);
        let mut visited = 0;
        let result = plan.map_queries_with_workspace(
            &ProductionControl::uncontrolled(),
            &work,
            &mut |query| {
                visited += 1;
                if query.scalar_subqueries().is_empty() {
                    assert!(budget.used() > 0);
                    invoking.cancel();
                }
                Ok((query, true))
            },
        );
        assert_eq!(result.unwrap_err().sqlstate(), Some(state));
        assert_eq!(visited, if limit == 0 { 2 } else { 3 });
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn cancelling_a_command_without_query_inputs_observes_the_invoking_request() {
    let command = UnifiedPlan::lower(crate::compile("BEGIN").unwrap().remove(0));
    let budget = MemoryBudget::new(0);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    invoking.cancel();
    let error = MutableExecutablePlan::uncontrolled(command)
        .map_queries_with_workspace(
            &ProductionControl::uncontrolled(),
            &ProductionControl::new(&budget, &original, &invoking),
            &mut |_| panic!("transaction commands have no query inputs"),
        )
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("57014"));
    assert_eq!(budget.peak(), 0);
}

#[test]
fn a_failed_child_edit_releases_pending_owners_and_preserves_the_sibling_reservation() {
    let source = query("SELECT (SELECT 1), (SELECT (SELECT 2)), (SELECT 3)");
    let budget = MemoryBudget::new(4 * 1024 * 1024);
    let sibling = budget.reserve(512).unwrap();
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let input = source.copy_for_rewrite(&control).unwrap();
    let retained = budget.used();
    let mut finished = 0;
    let error = input
        .try_map_query_inputs(
            &control,
            &control,
            |query, _| {
                let children = query.root_inputs();
                Ok((query, children))
            },
            |query| {
                finished += 1;
                if finished == 2 {
                    assert!(budget.used() > retained);
                    token.cancel();
                }
                Ok::<_, SQLError>(query)
            },
        )
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("57014"));
    assert_eq!(finished, 2);
    assert_eq!(budget.used(), sibling.bytes());
}
