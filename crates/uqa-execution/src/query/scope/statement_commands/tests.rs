//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::{memory::MemoryBudget, CancellationToken};
use uqa_sql::plan::{CTEPlan, UnifiedPlan};

fn isolated_output() -> Result<TupleOutputCommand, SQLError> {
    Arc::<TransactionCommandCounter>::default().allocate()
}

#[test]
fn nested_writes_use_the_running_statement_of_their_own_transaction() {
    use crate::mutation::statement_end::{enter_statement, tuple_write_command};
    let budget = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let first = Arc::<TransactionCommandCounter>::default();
    let second = Arc::<TransactionCommandCounter>::default();
    let start = |counter: &Arc<TransactionCommandCounter>| {
        enter_statement(StatementCommands::with_control(&control, || counter.allocate()).unwrap())
    };
    let outer = start(&first);
    assert_eq!(tuple_write_command(&first).unwrap(), 0);
    assert_eq!(tuple_write_command(&second).unwrap(), 0);
    {
        let _different = start(&second);
        assert_eq!(tuple_write_command(&second).unwrap(), 1);
        assert_eq!(tuple_write_command(&first).unwrap(), 0);
        let _nested = start(&first);
        assert_eq!(tuple_write_command(&first).unwrap(), 1);
        assert_eq!(tuple_write_command(&second).unwrap(), 1);
    }
    assert_eq!(tuple_write_command(&first).unwrap(), 0);
    drop(outer);
    assert_eq!(tuple_write_command(&first).unwrap(), 2);
    assert_eq!(tuple_write_command(&second).unwrap(), 2);
    assert_eq!(budget.used(), 0);
}

#[test]
fn exhausted_transaction_command_ids_never_wrap() {
    let counter = Arc::new(TransactionCommandCounter(parking_lot::Mutex::new(
        CommandVisibility {
            current: u32::MAX - 1,
            used: false,
            ..CommandVisibility::default()
        },
    )));
    assert_eq!(counter.allocate().unwrap().number(), u32::MAX - 1);
    for _ in 0..2 {
        assert_eq!(counter.allocate().err().unwrap().sqlstate(), Some("54000"));
    }
}

#[test]
fn combined_commands_reuse_the_pair_and_release_its_memory_with_the_transaction() {
    let bytes = uqa_core::memory::OwnedMap::<(u32, u32), u32>::entry_bytes();
    let budget = MemoryBudget::new(bytes * 3);
    let occupied = budget.reserve(bytes).unwrap();
    let counter = TransactionCommandCounter::default();
    assert_eq!(counter.combined_command_id(4, 9, &budget).unwrap(), 0);
    assert_eq!(counter.combined_command_id(5, 9, &budget).unwrap(), 1);
    assert_eq!(counter.combined_command_id(4, 9, &budget).unwrap(), 0);
    let next = MemoryBudget::new(bytes);
    assert!(counter.combined_command_id(4, 10, &next).is_err());
    drop(occupied);
    assert_eq!(counter.combined_command_id(4, 10, &next).unwrap(), 2);
    assert_eq!(budget.used(), bytes * 3);
    drop(counter);
    assert_eq!(budget.used(), 0);
    assert_eq!(next.used(), 0);
    assert_eq!(
        TransactionCommandCounter::default()
            .combined_command_id(5, 9, &budget)
            .unwrap(),
        0
    );
}

#[test]
fn only_used_command_ids_advance_at_visibility_boundaries() {
    let counter = Arc::<TransactionCommandCounter>::default();
    counter.advance().unwrap();
    counter.record_catalog_write();
    counter.record_catalog_write();
    counter.advance().unwrap();
    counter.advance().unwrap();
    let statement = counter.allocate().unwrap();
    counter.record_catalog_write();
    counter.advance().unwrap();
    counter.record_catalog_write();
    assert_eq!(statement.number(), 1);
    assert_eq!(counter.allocate().unwrap().number(), 3);
}

fn plans(sql: &str) -> Vec<CTEPlan> {
    let UnifiedPlan::Query(query) = UnifiedPlan::lower(uqa_sql::compile(sql).unwrap().remove(0))
    else {
        panic!("query")
    };
    query.ctes
}

fn scheduled(plan: &CTEPlan, deferred: bool) -> ScheduledCTE<'_> {
    ScheduledCTE { plan, deferred }
}

#[test]
fn postponed_cte_readers_keep_plan_owners_after_once_only_schedule_transfer() {
    let input = plans(&format!(
        "WITH first AS (SELECT '{}' AS payload), second AS (SELECT 2) SELECT 1",
        "x".repeat(4 << 20)
    ));
    let budget = MemoryBudget::new(16 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let commands = StatementCommands::with_control(&control, isolated_output).unwrap();
    assert_eq!(budget.used(), size_of::<StatementCommands>());
    commands
        .begin_data_modifying_with(
            [scheduled(&input[1], false), scheduled(&input[0], true)],
            &control,
        )
        .unwrap();
    assert!(commands.modifies_with());
    let before = budget.used();
    assert!(before > 4 << 20);
    let other = Arc::clone(&commands);
    let queue = commands.take_scheduled_postponed().unwrap();
    assert!(other.take_scheduled_postponed().is_none());
    assert_eq!(queue[0].0.name, "second");
    assert!(!queue[0].1);
    assert_eq!(queue[1].0.name, "first");
    assert!(queue[1].1);
    let independent = queue[1].0.clone();
    assert_eq!(budget.used(), before);
    drop(commands);
    assert_eq!(budget.used(), before);
    drop(other);
    assert_eq!(budget.used(), before - size_of::<StatementCommands>());
    drop(queue);
    assert!(budget.used() > 4 << 20 && budget.used() < before);
    assert_eq!(independent.name, "first");
    drop(independent);
    assert_eq!(budget.used(), 0);
}

#[test]
fn rejected_postponed_replacement_preserves_prior_schedule_and_releases_partial_work() {
    let input = plans(&format!(
        "WITH small AS (SELECT 1), large AS (SELECT '{}') SELECT 1",
        "x".repeat(4 << 20)
    ));
    let budget = MemoryBudget::new(16 << 20);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&budget, &original, &invoking);
    let commands = StatementCommands::with_control(&control, isolated_output).unwrap();
    commands
        .begin_data_modifying_with([scheduled(&input[0], true)], &control)
        .unwrap();
    let baseline = budget.used();
    let pointer = std::ptr::from_ref(commands.postponed.lock().as_ref().unwrap()[0].0.as_ref());
    let occupied = budget.reserve(budget.available() - (64 << 10)).unwrap();
    let mut result = None;
    let allocations = allocation_counter::measure(|| {
        result = Some(commands.begin_data_modifying_with(
            [scheduled(&input[0], false), scheduled(&input[1], false)],
            &control,
        ));
    });
    assert_eq!(result.unwrap().unwrap_err().sqlstate(), Some("53200"));
    assert!(allocations.bytes_total < 256 << 10, "{allocations:?}");
    assert_eq!(budget.used(), baseline + occupied.bytes());
    drop(occupied);
    for token in [&original, &invoking] {
        let entries = input.iter().enumerate().map(|(index, plan)| {
            if index == 1 {
                token.cancel();
            }
            scheduled(plan, false)
        });
        assert_eq!(
            commands
                .begin_data_modifying_with(entries, &control)
                .unwrap_err()
                .sqlstate(),
            Some("57014")
        );
        assert_eq!(budget.used(), baseline);
        token.reset();
    }
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let entries = input.iter().enumerate().map(|(index, plan)| {
            assert_eq!(index, 0, "injected schedule observation unwind");
            scheduled(plan, false)
        });
        commands
            .begin_data_modifying_with(entries, &control)
            .unwrap();
    }));
    assert!(unwind.is_err());
    assert_eq!(budget.used(), baseline);
    let retained = commands.take_scheduled_postponed().unwrap();
    assert_eq!(retained.len(), 1);
    assert!(retained[0].1);
    assert_eq!(std::ptr::from_ref(retained[0].0.as_ref()), pointer);
    drop((commands, retained));
    assert_eq!(budget.used(), 0);
}

#[test]
fn statement_owner_and_empty_schedule_admission_precede_state_publication() {
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let too_small = MemoryBudget::new(size_of::<StatementCommands>() - 1);
    let control = ProductionControl::new(&too_small, &original, &invoking);
    assert_eq!(
        StatementCommands::with_control(&control, isolated_output)
            .err()
            .unwrap()
            .sqlstate(),
        Some("53200")
    );
    assert_eq!(too_small.used(), 0);
    let ancestor = MemoryBudget::new(64 << 10);
    let budget = ancestor.child(64 << 10);
    let control = ProductionControl::new(&budget, &original, &invoking);
    let commands = StatementCommands::with_control(&control, isolated_output).unwrap();
    let baseline = budget.used();
    for token in [&original, &invoking] {
        token.cancel();
        assert_eq!(
            commands
                .begin_data_modifying_with([], &control)
                .unwrap_err()
                .sqlstate(),
            Some("57014")
        );
        assert!(!commands.modifies_with());
        assert!(commands.take_scheduled_postponed().is_none());
        assert_eq!(budget.used(), baseline);
        assert_eq!(ancestor.used(), baseline);
        assert_eq!(
            StatementCommands::with_control(&control, isolated_output)
                .err()
                .unwrap()
                .sqlstate(),
            Some("57014")
        );
        token.reset();
    }
    commands.begin_data_modifying_with([], &control).unwrap();
    assert!(commands.modifies_with());
    assert!(commands.take_scheduled_postponed().unwrap().is_empty());
    assert!(commands.take_scheduled_postponed().is_none());
    drop(commands);
    assert_eq!(ancestor.used(), 0);
}

#[test]
fn relation_references_are_statement_scoped_and_transaction_local() {
    use crate::mutation::statement_end::{enter_statement, open_relation, relation_in_use};
    let budget = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let first = Arc::<TransactionCommandCounter>::default();
    let second = Arc::<TransactionCommandCounter>::default();
    let start = |counter: &Arc<TransactionCommandCounter>| {
        enter_statement(StatementCommands::with_control(&control, || counter.allocate()).unwrap())
    };
    let outer = start(&first);
    open_relation(&first, 1).unwrap();
    let held = budget.used();
    open_relation(&first, 1).unwrap();
    assert_eq!(held, budget.used());
    {
        let _remote = start(&second);
        assert!(!relation_in_use(&second, 1));
        open_relation(&second, 1).unwrap();
        let _nested = start(&first);
        open_relation(&first, 2).unwrap();
        assert!(relation_in_use(&first, 1));
        assert!(relation_in_use(&first, 2));
        assert!(!relation_in_use(&second, 2));
    }
    assert!(relation_in_use(&first, 1));
    assert!(!relation_in_use(&second, 1));
    assert!(!relation_in_use(&first, 2));
    drop(outer);
    assert!(!relation_in_use(&first, 1));
    assert_eq!(budget.used(), 0);
}
