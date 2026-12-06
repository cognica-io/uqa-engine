//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The row triggers a statement fires, resolved once for each table and event it writes.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use uqa_sql::{
    ast::{TriggerEvent, TriggerTiming},
    catalog::events::{ResolvedTrigger, StoredTrigger},
    error::Result,
};

use super::context::TriggerContext;

/// The triggers of one table for a timing, an event and the columns an update names.
struct Resolved {
    timing: TriggerTiming,
    event: TriggerEvent,
    updated_columns: Option<Vec<String>>,
    triggers: Rc<[ResolvedTrigger]>,
}

thread_local! {
    /// What each statement in progress on this thread has resolved for the tables it writes, innermost statement last.
    static STATEMENTS: RefCell<Vec<HashMap<String, Vec<Resolved>>>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn enter() {
    STATEMENTS.with(|statements| statements.borrow_mut().push(HashMap::new()));
}

pub(super) fn leave() {
    STATEMENTS.with(|statements| {
        let removed = statements.borrow_mut().pop();
        debug_assert!(removed.is_some(), "row trigger scope stack underflow");
    });
}

/// The row triggers of `table` for `timing` and `event`, whatever replication role fires them.
///
/// Resolving them names the table, walks its partition ancestors and copies the definitions, and a statement asks before and after every row it writes. `PostgreSQL` copies a relation's trigger descriptor when a statement begins to write the relation (`InitResultRelInfo`), so a statement fires the triggers that existed then: one created while it runs waits for the next statement, and one dropped while it runs still fires for the rest of it. A statement therefore resolves once for each table, timing, event and set of updated columns. Outside a statement every call resolves.
pub(super) fn resolve(
    context: &TriggerContext<'_>,
    table: &str,
    timing: TriggerTiming,
    event: TriggerEvent,
    updated_columns: Option<&[String]>,
) -> Result<Rc<[ResolvedTrigger]>> {
    let known = STATEMENTS.with(|statements| {
        let statements = statements.borrow();
        statements
            .last()?
            .get(table)?
            .iter()
            .find(|resolved| {
                resolved.timing == timing
                    && resolved.event == event
                    && resolved.updated_columns.as_deref() == updated_columns
            })
            .map(|resolved| Rc::clone(&resolved.triggers))
    });
    if let Some(triggers) = known {
        return Ok(triggers);
    }
    let triggers: Rc<[ResolvedTrigger]> = context
        .catalog
        .resolve_row_triggers(table, timing, event, updated_columns)?
        .into();
    STATEMENTS.with(|statements| {
        if let Some(statement) = statements.borrow_mut().last_mut() {
            statement
                .entry(table.to_owned())
                .or_default()
                .push(Resolved {
                    timing,
                    event,
                    updated_columns: updated_columns.map(<[String]>::to_vec),
                    triggers: Rc::clone(&triggers),
                });
        }
    });
    Ok(triggers)
}

/// Whether `trigger` fires in the session's replication role as it stands now. `PostgreSQL` reads the role at each firing (`TriggerEnabled`), so a trigger that changes it decides for every trigger after it, of its own row as well.
pub(super) fn fires(context: &TriggerContext<'_>, trigger: &StoredTrigger) -> bool {
    if context.referrers.session_replication_role_is_replica() {
        trigger.enabled.fires_in_replica()
    } else {
        trigger.enabled.fires_in_origin()
    }
}

/// Check each partition clone that returns a replacement tuple before firing the next trigger.
pub(super) fn check_insert_partition(
    context: &TriggerContext<'_>,
    table: &str,
    selected: &ResolvedTrigger,
    returned: &crate::routines::TriggerResult,
) -> Result<()> {
    use crate::routines::{TriggerInput, TriggerTuple};
    let Some(partition) = &selected.cloned_to else {
        return Ok(());
    };
    if matches!(returned.tuple, TriggerTuple::Original(TriggerInput::New)) {
        return Ok(());
    }
    let Some(document) = super::trigger_document(context, table, returned.value.clone())? else {
        return Ok(());
    };
    if context
        .catalog
        .trigger_partition_accepts_row(table, &document)?
    {
        return Ok(());
    }
    Err(uqa_sql::SQLError::Diagnostic {
        sqlstate: "0A000".into(),
        message:
            "moving row to another partition during a BEFORE FOR EACH ROW trigger is not supported"
                .into(),
        detail: Some(format!(
            "Before executing trigger \"{}\", the row was to be in partition \"{}.{}\".",
            selected.trigger.definition.name, partition.schema, partition.name
        )),
        hint: None,
    })
}
