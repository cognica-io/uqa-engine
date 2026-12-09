//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Select the handlers in name order before invoking any function for this event.

use crate::{
    catalog::context::CatalogContext,
    routines::invocation::{context::RoutineInvocationContext, execute_event_trigger_routine},
};
use uqa_core::memory::ProductionVec;
use uqa_sql::{ast::CommandTag, catalog::events::DatabaseEvent, SQLError};

pub fn fire(
    catalog: &CatalogContext<'_>,
    routines: &RoutineInvocationContext<'_>,
    event: DatabaseEvent,
    tag: CommandTag,
    replica: bool,
) -> Result<bool, SQLError> {
    let resources = catalog.session.catalog_row_resources()?;
    let control = resources.control();
    let mut selected = ProductionVec::new(control);
    {
        let snapshot = catalog.catalog_read_view();
        for trigger in snapshot.snapshot().definitions.event_triggers.values() {
            control.check()?;
            if trigger.enabled.fires(replica) && trigger.selection.matches(event, tag, &control)? {
                selected.push_produced(
                    control.finish(trigger.function_oid, control.empty_reservation())?,
                )?;
            }
        }
    }
    let selected = selected.finish()?;
    for oid in selected.iter() {
        control.check()?;
        let view = catalog.catalog_read_view();
        let function = view
            .sql_function_by_oid(oid.get())?
            .ok_or_else(|| SQLError::Internal(format!("cache lookup failed for function {oid}")))?;
        execute_event_trigger_routine(routines, function, event, tag)?;
    }
    Ok(!selected.is_empty())
}
