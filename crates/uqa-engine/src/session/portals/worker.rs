//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain the child Engine and delegated statement gate throughout portal execution.

use crate::{Engine, SessionPortalWorker};
use std::sync::Arc;
use uqa_execution::statement::portal::PortalQuery;

pub(crate) fn start_session_portal_worker(
    engine: Engine,
    query: Arc<PortalQuery>,
    directional: bool,
) -> SessionPortalWorker {
    let thread_context = engine.statement_thread_context();
    SessionPortalWorker::spawn(move |requests, responses| {
        let _statement_gate = engine.runtime.statement_gate.delegate_to_current_thread();
        uqa_execution::statement::portal::worker::run_batched(
            &engine,
            &thread_context,
            &query.plan,
            &query.params,
            directional,
            requests,
            responses,
        );
    })
}
