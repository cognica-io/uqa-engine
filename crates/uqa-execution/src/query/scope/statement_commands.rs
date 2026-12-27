//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The commands of one statement and what they leave for the statement's end.

use crate::mutation::candidate::PhysicalDocumentIdentity;
use crate::mutation::triggers::queue::AfterTriggerQueue;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use uqa_core::memory::{
    BudgetedMap, MemoryBudget, MemoryReservation, Produced, ProductionControl, ProductionVec,
};
use uqa_sql::{plan::RetainedCTEPlan, semantics::cte_strategy::ScheduledCTE, SQLError};

type PostponedCTEs = Produced<Vec<(RetainedCTEPlan, bool)>>;

/// One sequence per top-level transaction. Savepoints and nested statements allocate from the same sequence.
#[derive(Default)]
pub struct TransactionCommandCounter(parking_lot::Mutex<CommandVisibility>);

#[derive(Default)]
struct CommandVisibility {
    current: u32,
    used: bool,
    combined: Option<BudgetedMap<(u32, u32), u32>>,
}

impl CommandVisibility {
    fn advance(&mut self) -> Result<(), SQLError> {
        if self.used {
            self.current = self
                .current
                .checked_add(1)
                .filter(|next| *next != u32::MAX)
                .ok_or_else(|| SQLError::Routine {
                    sqlstate: "54000".into(),
                    message: "cannot have more than 2^32-2 commands in a transaction".into(),
                })?;
            self.used = false;
        }
        Ok(())
    }
}

/// The output command recorded by one modifying or row-marking SQL statement.
pub struct TupleOutputCommand {
    transaction: Arc<TransactionCommandCounter>,
    number: u32,
}

impl TransactionCommandCounter {
    /// The physical command word for a tuple inserted and retired in this transaction. A pair keeps its first number across commands and savepoints.
    pub fn combined_command_id(
        &self,
        insertion: u32,
        deletion: u32,
        memory: &MemoryBudget,
    ) -> Result<u32, SQLError> {
        let mut visibility = self.0.lock();
        let commands = visibility
            .combined
            .get_or_insert_with(|| BudgetedMap::new(memory));
        let pair = (insertion, deletion);
        if let Some(id) = commands.get(&pair) {
            return Ok(*id);
        }
        let id = u32::try_from(commands.len())
            .map_err(|_| uqa_core::memory::MemoryError::SizeOverflow)?;
        commands.insert(pair, id)?;
        Ok(id)
    }

    /// A catalog tuple written in the current visibility group uses the same command as its siblings.
    pub fn record_catalog_write(&self) {
        self.0.lock().used = true;
    }

    /// Make writes from the preceding command visible before starting work that can observe them.
    pub fn advance(&self) -> Result<(), SQLError> {
        self.0.lock().advance()
    }

    pub fn allocate(self: &Arc<Self>) -> Result<TupleOutputCommand, SQLError> {
        let mut visibility = self.0.lock();
        visibility.advance()?;
        visibility.used = true;
        Ok(TupleOutputCommand {
            transaction: Arc::clone(self),
            number: visibility.current,
        })
    }
}

impl TupleOutputCommand {
    #[must_use]
    pub fn number(&self) -> u32 {
        self.number
    }
}

/// The commands of one statement and what they leave for its end, shared by every scope of the statement. `PostgreSQL` runs a statement under one command id and one AFTER trigger query level: the AFTER events of the statement's commands, its data-modifying WITH items and the referential actions those take among them, wait in one queue until the statement has finished (`AfterTriggerEndQuery`), and a row that one of its commands wrote is `TM_SelfModified` to the others.
#[derive(Default)]
pub struct StatementCommands {
    output_command: Option<TupleOutputCommand>,
    /// Physical relations opened by any command of this statement remain in
    /// use until its last queued AFTER event has run.
    opened: parking_lot::Mutex<uqa_core::memory::OwnedSet<u32>>,
    allowance: Option<MemoryBudget>,
    /// Whether the statement's WITH modifies data, which makes its commands leave their AFTER events for the statement's end.
    modifies_with: AtomicBool,
    /// The WITH items that run once the primary query has finished, in the order they run.
    postponed: parking_lot::Mutex<Option<PostponedCTEs>>,
    /// The rows the statement's commands inserted, updated or deleted, which a statement whose WITH modifies data keeps.
    written: parking_lot::Mutex<BTreeSet<PhysicalDocumentIdentity>>,
    /// The rows that statements the statement started wrote: statements of its triggers and of the functions it calls, and their referential actions, which run under later command ids.
    triggered: parking_lot::Mutex<BTreeSet<PhysicalDocumentIdentity>>,
    after_triggers: AfterTriggerQueue,
    _memory: Option<MemoryReservation>,
}

impl StatementCommands {
    /// Admit the shared command owner before allocation. Its queues retain their own independently admitted payloads.
    pub(crate) fn with_control(
        control: &ProductionControl<'_>,
        allocate: impl FnOnce() -> Result<TupleOutputCommand, SQLError>,
    ) -> Result<Arc<Self>, SQLError> {
        let memory = control.reserve(size_of::<Self>())?;
        Ok(Arc::new(Self {
            output_command: Some(allocate()?),
            allowance: control.budget().cloned(),
            _memory: memory,
            ..Self::default()
        }))
    }

    pub fn open_relation(&self, oid: u32) -> Result<(), SQLError> {
        let mut opened = self.opened.lock();
        if let Some(memory) = self.allowance.as_ref() {
            opened.insert_budgeted(oid, memory)?;
        } else {
            opened.insert(oid);
        }
        Ok(())
    }

    pub(crate) fn uses_relation(&self, oid: u32) -> bool {
        self.opened.lock().contains(&oid)
    }

    pub(crate) fn output_command_for(
        &self,
        transaction: &Arc<TransactionCommandCounter>,
    ) -> Option<u32> {
        self.output_command.as_ref().and_then(|command| {
            Arc::ptr_eq(&command.transaction, transaction).then_some(command.number)
        })
    }

    /// Prepare the complete postponed schedule before changing this statement's command state. A failure leaves an existing schedule and its owners intact.
    pub(crate) fn begin_data_modifying_with<'a>(
        &self,
        postponed: impl IntoIterator<Item = ScheduledCTE<'a>>,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let mut schedule = ProductionVec::new(*control);
        for entry in postponed {
            schedule.reserve(1)?;
            let plan = RetainedCTEPlan::capture(entry.plan, control)?;
            schedule.push_produced(
                control.finish((plan, entry.deferred), control.empty_reservation())?,
            )?;
        }
        let schedule = schedule.finish()?;
        *self.postponed.lock() = Some(schedule);
        self.modifies_with.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub fn modifies_with(&self) -> bool {
        self.modifies_with.load(Ordering::Relaxed)
    }

    pub fn after_triggers(&self) -> &AfterTriggerQueue {
        &self.after_triggers
    }

    /// Move the once-only schedule together with its vector and immutable plan owners. Readers may share a selected plan without extending unrelated schedule storage.
    pub(crate) fn take_scheduled_postponed(&self) -> Option<PostponedCTEs> {
        self.postponed.lock().take()
    }

    pub fn note_written(&self, rows: impl IntoIterator<Item = PhysicalDocumentIdentity>) {
        self.written.lock().extend(rows);
    }

    /// Whether one of the statement's commands wrote `row`, which the statement's later commands find in their snapshot as a row the statement already modified.
    pub fn wrote(&self, row: &PhysicalDocumentIdentity) -> bool {
        self.written.lock().contains(row)
    }

    pub fn note_triggered(&self, rows: impl IntoIterator<Item = PhysicalDocumentIdentity>) {
        self.triggered.lock().extend(rows);
    }

    /// Whether a statement that this statement started wrote `row`, which `PostgreSQL` finds modified by a later command than the statement's own (`TM_SelfModified` with another `cmax`).
    pub fn triggered_write(&self, row: &PhysicalDocumentIdentity) -> bool {
        self.triggered.lock().contains(row)
    }
}

#[cfg(test)]
mod tests;
