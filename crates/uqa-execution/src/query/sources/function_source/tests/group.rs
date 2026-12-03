//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::test_support::Runtime;
use super::*;
use crate::query::table_functions::TableFunctionCall;
use crate::{OwnedPhysicalRow, PhysicalRow, RowSchema};
use std::cell::Cell;
use std::sync::atomic::Ordering;
use uqa_core::Value;
use uqa_sql::{ast::FunctionBinding, plan::TableFunctionPlan, ColumnType};

fn projection() -> FunctionProjection<'static> {
    FunctionProjection {
        emit_lock_origins: false,
        control: uqa_core::memory::ProductionControl::uncontrolled(),
    }
}

fn source() -> SourcePlan {
    SourcePlan::FunctionGroup {
        functions: ["two_payload", "one_payload"]
            .into_iter()
            .map(|name| TableFunctionPlan {
                name: name.into(),
                binding: Some(FunctionBinding::builtin_by_name(name, None)),
                output_name: name.into(),
                relations: None,
                args: vec![uqa_sql::ScalarExpr::Literal(Value::Str(
                    "x".repeat(64 * 1024),
                ))],
                column_aliases: vec![],
                column_types: vec![],
            })
            .collect(),
        alias: Some("zipped".into()),
        column_aliases: vec![
            "a".into(),
            "a_length".into(),
            "b".into(),
            "b_length".into(),
            "n".into(),
        ],
        ordinality: true,
    }
}

fn outer(value: i64) -> OwnedPhysicalRow {
    OwnedPhysicalRow::new(
        RowSchema::with_types(vec!["outer".into()], vec![Some(ColumnType::BigInteger)]),
        PhysicalRow::from_values(vec![Value::Int(value)]),
    )
}

fn initialize<'a>(
    source: &FunctionSource<'_>,
    runtime: &Arc<dyn SetFunctionRuntime + 'a>,
    outer: &OwnedPhysicalRow,
) -> InitializedFunctionSource<'a> {
    let call = TableFunctionCall {
        name: source.name,
        binding: source.binding,
        output_name: source.output_name,
        relations: None,
        args: source.args,
        function_states: None,
        routine_descriptions: None,
        alias: None,
        column_aliases: &[],
        ordinality: false,
        column_types: &[],
    };
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    let call = super::super::PreparedFunctionCall::capture(&call, false, &control, |argument| {
        Ok(argument.clone_with_control(&control)?)
    })
    .unwrap();
    let columns = vec!["input".into(), "payload_length".into()];
    InitializedFunctionSource {
        schema: RowSchema::with_types(columns, vec![Some(ColumnType::BigInteger); 2]),
        rows: deferred_function_rows(
            Arc::clone(&call),
            Arc::clone(runtime),
            &[],
            Some(outer.clone()),
            2,
            &control,
        )
        .unwrap(),
        prepared: Some(call),
    }
}

#[test]
fn correlated_groups_prepare_once_and_keep_live_values_padding_and_ordinality() {
    let observer = Arc::new(Runtime::default());
    *observer.scope.lock().unwrap() = Some(RoutineDescriptionScope::default());
    let runtime: Arc<dyn SetFunctionRuntime> = observer.clone();
    let group = PreparedFunctionGroup::default();
    let source = source();
    let preparations = Cell::new(0);
    for value in 0..512 {
        let outer = outer(value);
        let operator = group
            .build(&source, &[], projection(), &runtime, &outer, |source| {
                assert_eq!(observer.calls.load(Ordering::Relaxed), 0);
                preparations.set(preparations.get() + 1);
                Ok(initialize(source, &runtime, &outer))
            })
            .unwrap();
        assert_eq!(preparations.get(), 2);
        assert_eq!(observer.calls.load(Ordering::Relaxed), value as usize * 2);
        let rows = crate::SQLRowStream::from_source(
            crate::physical::demand::OperatorRows::open(operator).unwrap(),
        )
        .map(|row| {
            let row = row.unwrap();
            (0..5)
                .map(|position| row.physical_value_at(position).unwrap().clone())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
        assert_eq!(
            rows,
            vec![
                vec![
                    Value::Int(value),
                    Value::Int(65536),
                    Value::Int(value),
                    Value::Int(65536),
                    Value::Int(1)
                ],
                vec![
                    Value::Int(value + 1),
                    Value::Int(65536),
                    Value::Null,
                    Value::Null,
                    Value::Int(2)
                ],
            ]
        );
    }
    assert_eq!(observer.calls.load(Ordering::Relaxed), 1024);
}

#[test]
fn correlated_group_descriptions_decline_changed_scope_schema_and_mutable_hooks() {
    let observer = Arc::new(Runtime::default());
    *observer.scope.lock().unwrap() = Some(RoutineDescriptionScope::default());
    let runtime: Arc<dyn SetFunctionRuntime> = observer.clone();
    let group = PreparedFunctionGroup::default();
    let source = source();
    let preparations = Cell::new(0);
    let build = |outer: &OwnedPhysicalRow| {
        drop(
            group
                .build(&source, &[], projection(), &runtime, outer, |source| {
                    preparations.set(preparations.get() + 1);
                    Ok(initialize(source, &runtime, outer))
                })
                .unwrap(),
        );
    };
    let mut row = outer(10);
    build(&row);
    build(&outer(20));
    assert_eq!(preparations.get(), 2);
    row.schema = RowSchema::with_types(vec!["changed".into()], vec![Some(ColumnType::Integer)]);
    build(&row);
    assert_eq!(preparations.get(), 4);
    *observer.scope.lock().unwrap() = Some(RoutineDescriptionScope::default());
    build(&outer(30));
    assert_eq!(preparations.get(), 6);
    *observer.scope.lock().unwrap() = None;
    build(&outer(40));
    build(&outer(50));
    assert_eq!(preparations.get(), 10);
    assert_eq!(observer.calls.load(Ordering::Relaxed), 0);
}

#[test]
fn correlated_group_initialization_failure_precedes_every_member_effect() {
    let observer = Arc::new(Runtime::default());
    *observer.scope.lock().unwrap() = Some(RoutineDescriptionScope::default());
    let runtime: Arc<dyn SetFunctionRuntime> = observer.clone();
    let group = PreparedFunctionGroup::default();
    let source = source();
    let row = outer(1);
    let result = group.build(&source, &[], projection(), &runtime, &row, |source| {
        if source.name == "one_payload" {
            return Err(SQLError::Internal("second member rejected".into()));
        }
        Ok(initialize(source, &runtime, &row))
    });
    assert!(
        matches!(result, Err(SQLError::Internal(message)) if message == "second member rejected")
    );
    assert_eq!(observer.calls.load(Ordering::Relaxed), 0);
    assert!(group.description.get().is_none());
}

#[test]
fn correlated_group_scope_change_during_preparation_prevents_publication() {
    let observer = Arc::new(Runtime::default());
    *observer.scope.lock().unwrap() = Some(RoutineDescriptionScope::default());
    let runtime: Arc<dyn SetFunctionRuntime> = observer.clone();
    let group = PreparedFunctionGroup::default();
    let source = source();
    let row = outer(1);
    drop(
        group
            .build(&source, &[], projection(), &runtime, &row, |source| {
                if source.name == "one_payload" {
                    *observer.scope.lock().unwrap() = None;
                }
                Ok(initialize(source, &runtime, &row))
            })
            .unwrap(),
    );
    assert!(group.description.get().is_none());
    assert_eq!(observer.calls.load(Ordering::Relaxed), 0);
}

#[test]
fn correlated_group_construction_closes_owned_scans_and_keeps_cleanup_errors() {
    struct Source(Arc<std::sync::atomic::AtomicUsize>);
    impl crate::SQLRowSource<PhysicalRow> for Source {
        fn next_row(&mut self) -> Result<Option<PhysicalRow>, SQLError> {
            panic!("construction must not consume the scan")
        }
        fn close(&mut self) -> Result<(), SQLError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(SQLError::Routine {
                sqlstate: "58030".into(),
                message: "correlated scan cleanup failed".into(),
            })
        }
    }
    for reject_second in [true, false] {
        let runtime: Arc<dyn SetFunctionRuntime> = Arc::new(Runtime::default());
        let group = PreparedFunctionGroup::default();
        let closes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let result = group.build(
            &source(),
            &[],
            projection(),
            &runtime,
            &outer(1),
            |source| {
                if reject_second && source.name == "one_payload" {
                    return Err(SQLError::Routine {
                        sqlstate: "22012".into(),
                        message: "second initialization failed".into(),
                    });
                }
                Ok(InitializedFunctionSource {
                    schema: RowSchema::with_types(
                        vec!["value".into()],
                        vec![Some(ColumnType::Integer)],
                    ),
                    rows: crate::SQLRowStream::from_source(Source(Arc::clone(&closes))),
                    prepared: None,
                })
            },
        );
        let error = result.err().expect("member or alias validation must fail");
        assert_eq!(
            error.sqlstate(),
            Some(if reject_second { "22012" } else { "42P10" })
        );
        assert!(error
            .detail()
            .unwrap()
            .contains("correlated scan cleanup failed"));
        assert_eq!(
            closes.load(Ordering::SeqCst),
            if reject_second { 1 } else { 2 }
        );
        assert!(group.description.get().is_none());
    }
}

#[test]
fn optional_descriptions_preserve_the_required_group_construction_allowance() {
    use uqa_core::{
        memory::{MemoryBudget, ProductionControl},
        CancellationToken,
    };
    let source = source();
    let row = outer(9);
    let cancel = CancellationToken::new();
    let run = |memory: &MemoryBudget, scoped: bool| -> Result<(), SQLError> {
        let observer = Arc::new(Runtime::default());
        if scoped {
            *observer.scope.lock().unwrap() = Some(RoutineDescriptionScope::default());
        }
        let runtime: Arc<dyn SetFunctionRuntime> = observer.clone();
        let group = PreparedFunctionGroup::default();
        let projection = FunctionProjection {
            emit_lock_origins: false,
            control: ProductionControl::new(memory, &cancel, &cancel),
        };
        let operator = group.build(&source, &[], projection, &runtime, &row, |member| {
            Ok(initialize(member, &runtime, &row))
        })?;
        assert_eq!(observer.calls.load(Ordering::Relaxed), 0);
        let mut rows = crate::SQLRowStream::from_source(
            crate::physical::demand::OperatorRows::open(operator).unwrap(),
        );
        assert_eq!(
            rows.next().unwrap()?.physical_value_at(4),
            Some(&Value::Int(1))
        );
        let second = rows.next().unwrap()?;
        assert_eq!(second.physical_value_at(2), Some(&Value::Null));
        assert_eq!(second.physical_value_at(4), Some(&Value::Int(2)));
        assert!(rows.next().is_none());
        Ok(())
    };
    let reference = MemoryBudget::new(1 << 20);
    run(&reference, false).unwrap();
    assert_eq!(reference.used(), 0);
    let minimum = MemoryBudget::new(reference.peak());
    run(&minimum, true).unwrap();
    assert_eq!(minimum.used(), 0);
    let short = MemoryBudget::new(reference.peak() - 1);
    assert_eq!(run(&short, true).unwrap_err().sqlstate(), Some("53200"));
    assert_eq!(short.used(), 0);
    cancel.cancel();
    assert_eq!(run(&minimum, true).unwrap_err().sqlstate(), Some("57014"));
    assert_eq!(minimum.used(), 0);
}
