//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bounds for the waits of concurrent schedules, which assert an order of events and never a speed.

use std::time::{Duration, Instant};
use uqa_core::Value;

/// How long a schedule waits for a step that has to complete. The bound only ends a test whose step never completes: a loaded machine takes many times what the step takes on an idle one.
pub(crate) const COMPLETION: Duration = Duration::from_secs(60);

/// Observe a live edge in the same database, including a holder running in another process.
pub(crate) fn blocked_by(
    observer: &crate::Engine,
    waiter_pid: i32,
    blocker_pid: i32,
    finished: impl Fn() -> bool,
) -> bool {
    let expected = Value::Int(i64::from(blocker_pid));
    let params = [uqa_sql::SQLParam::Scalar(Value::Int(i64::from(waiter_pid)))];
    let deadline = Instant::now() + COMPLETION;
    loop {
        let result = observer
            .sql(
                "SELECT pg_catalog.pg_blocking_pids($1::integer) AS blockers",
                &params,
            )
            .unwrap();
        let Value::Array(blockers) = &result.rows[0]["blockers"] else {
            panic!("expected an integer array: {:?}", result.rows);
        };
        if blockers.elements().contains(&expected) {
            return true;
        }
        if finished() || Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}
