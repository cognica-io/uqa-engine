//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Deterministic interleavings at the detached SQL comparison boundary.

use super::*;

const INDEX: Group = [11; 16];

fn counts(manager: &RowLockManager) -> (i64, i64) {
    manager
        .comparison_directory()
        .unwrap()
        .access(|db, _| {
            db.query_row(
            "SELECT (SELECT count(*) FROM comparison_keys), (SELECT count(*) FROM comparison_pins)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).map_err(error)
        })
        .unwrap()
}

fn reserve(manager: &RowLockManager, n: i64) -> ([u8; 32], KeyReservationIdentity) {
    manager
        .comparison_identity(
            INDEX,
            &Value::Int(n),
            &StorageReadControl::with_limit(1 << 20),
            |stored| {
                let Value::Int(v) = stored else {
                    panic!("not a stored integer")
                };
                Ok(n.unsigned_abs() == v.unsigned_abs())
            },
        )
        .unwrap()
}

#[test]
fn a_comparison_observes_an_equivalent_key_added_while_it_was_detached() {
    let manager = RowLockManager::new();
    let seed = reserve(&manager, 1);
    let mut contender = None;
    let result = manager
        .comparison_identity(
            INDEX,
            &Value::Int(-2),
            &StorageReadControl::with_limit(1 << 20),
            |stored| {
                if stored == &Value::Int(1) {
                    let directory = manager.comparison_directory()?;
                    match &*directory {
                        Directory::Local(registry) => assert!(registry.try_lock().is_some()),
                        #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
                        Directory::Shared(_) => panic!("local manager"),
                    }
                    contender = Some(reserve(&manager, 2));
                }
                Ok(stored == &Value::Int(2))
            },
        )
        .unwrap();
    let contender = contender.unwrap();
    assert_ne!(seed.0, result.0);
    assert_eq!(contender.0, result.0);
    assert_eq!(contender.1.table_key(), result.1.table_key());
    assert_eq!(counts(&manager), (2, 2));
    drop((seed, contender));
    assert_eq!(counts(&manager), (1, 1));
    drop(result);
    assert_eq!(counts(&manager), (0, 0));
}

#[test]
fn a_retired_match_cannot_take_the_identity_of_another_generation() {
    let manager = RowLockManager::new();
    let mut holder = Some(reserve(&manager, 1));
    let first = holder.as_ref().unwrap().0;
    let mut replacement = None;
    let mut samples = Vec::new();
    let result = manager
        .comparison_identity(
            INDEX,
            &Value::Int(-1),
            &StorageReadControl::with_limit(1 << 20),
            |stored| {
                samples.push(stored.clone());
                if holder.take().is_some() {
                    replacement = Some(reserve(&manager, -1));
                }
                Ok(true)
            },
        )
        .unwrap();
    assert_eq!(samples, [Value::Int(1), Value::Int(-1)]);
    assert_ne!(result.0, first);
    assert_eq!(result.0, replacement.unwrap().0);
    drop(result);
    assert_eq!(counts(&manager), (0, 0));
}

#[test]
fn errors_and_cancellation_never_leave_a_partial_reservation() {
    let manager = RowLockManager::new();
    let seed = reserve(&manager, 3);
    let control = StorageReadControl::with_limit(1 << 20);
    let error = manager
        .comparison_identity(INDEX, &Value::Int(-3), &control, |_| {
            Err(SQLError::Routine {
                sqlstate: "22012".into(),
                message: "division by zero".into(),
            })
        })
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("22012"));
    let error = manager
        .comparison_identity(INDEX, &Value::Int(-3), &control, |_| {
            control.cancellation().cancel();
            Ok(true)
        })
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("57014"));
    assert_eq!(counts(&manager), (1, 1));
    drop(seed);
    assert_eq!(counts(&manager), (0, 0));
}
